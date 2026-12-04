//! A player's connection: handshake, status, login, then relaying between the client
//! and its current backend, with server switching via the configuration phase.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

use crate::auth::{self, KeyPair, Profile};
use crate::backend::{self, Player};
use crate::codec::{Conn, PacketReader, PacketWriter};
use crate::commands;
use crate::component::Text;
use crate::config::Config;
use crate::messages;
use crate::packets::{self, PlayPackets};
use crate::ping;
use crate::protocol::{Packet, Reader, Writer};
use crate::proxy_protocol;
use crate::seamless::{self as swap, EntityMap, LayoutTable, WorldTracker};
use crate::versions::{self, Ids, p};
use crate::world::Leftovers;

pub struct Proxy {
    cfg: std::sync::RwLock<Arc<Config>>,
    /// Where `reload` reads the config from (None in tests).
    config_path: Option<PathBuf>,
    pub keys: KeyPair,
    pub http: reqwest::Client,
    /// Sent in Login Success since 26.2.
    pub session_id: Uuid,
    players: Mutex<HashMap<Uuid, PlayerEntry>>,
    /// Latest ping result per server name (filled by crate::ping).
    pub statuses: Mutex<BTreeMap<String, ping::Status>>,
}

struct PlayerEntry {
    name: String,
    server: String,
    control: mpsc::UnboundedSender<Control>,
}

/// Orders the console gives a player's session.
pub enum Control {
    Send(String),
    Kick(Text),
    Message(Text),
}

impl Proxy {
    pub fn new(cfg: Config, config_path: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            cfg: std::sync::RwLock::new(Arc::new(cfg)),
            config_path,
            keys: KeyPair::generate()?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
            session_id: Uuid::new_v4(),
            players: Mutex::new(HashMap::new()),
            statuses: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    pub fn reload(&self) -> Result<Vec<String>> {
        let path = self.config_path.as_deref().context("no config file")?;
        let new_cfg = Config::load(path)?;
        let mut warnings = Vec::new();
        {
            let mut guard = self.cfg.write().unwrap();
            if new_cfg.bind != guard.bind {
                warnings.push("bind address changed: restart Sweep to apply it".into());
            }
            *guard = Arc::new(new_cfg);
        }
        tracing::info!("config reloaded");
        Ok(warnings)
    }

    pub fn online(&self) -> usize {
        self.players.lock().unwrap().len()
    }

    pub fn player_list(&self) -> Vec<(String, String)> {
        let mut list: Vec<(String, String)> = self
            .players
            .lock()
            .unwrap()
            .values()
            .map(|p| (p.name.clone(), p.server.clone()))
            .collect();
        list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        list
    }

    pub fn server_players(&self, server: &str) -> usize {
        self.players
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.server == server)
            .count()
    }

    pub fn control(&self, name: &str, c: Control) -> bool {
        let players = self.players.lock().unwrap();
        if let Some(p) = players.values().find(|p| p.name.eq_ignore_ascii_case(name)) {
            p.control.send(c).is_ok()
        } else {
            false
        }
    }

    pub fn broadcast(&self, make: impl Fn() -> Control) -> usize {
        let players = self.players.lock().unwrap();
        let mut count = 0;
        for p in players.values() {
            if p.control.send(make()).is_ok() {
                count += 1;
            }
        }
        count
    }

    pub fn status(&self, server: &str) -> Option<ping::Status> {
        self.statuses.lock().unwrap().get(server).cloned()
    }

    fn sample_players(&self) -> Vec<serde_json::Value> {
        self.players
            .lock()
            .unwrap()
            .iter()
            .take(12)
            .map(|(uuid, p)| {
                serde_json::json!({
                    "name": p.name,
                    "id": uuid.to_string(),
                })
            })
            .collect()
    }
}

/// Removes the player from the online set when the session ends, however it ends.
struct OnlineGuard<'a>(&'a Proxy, Uuid);

impl Drop for OnlineGuard<'_> {
    fn drop(&mut self) {
        self.0.players.lock().unwrap().remove(&self.1);
    }
}

pub async fn handle(proxy: Arc<Proxy>, mut stream: TcpStream, mut addr: SocketAddr) -> Result<()> {
    if proxy.cfg().proxy_protocol {
        match timeout(
            Duration::from_secs(5),
            proxy_protocol::read_header(&mut stream),
        )
        .await
        {
            Err(_) => bail!("PROXY header timeout"),
            Ok(res) => {
                if let Some(real) = res? {
                    addr = real;
                }
            }
        }
    }
    let mut conn = Conn::new(stream);
    let hs = timeout(Duration::from_secs(10), conn.read())
        .await
        .context("handshake timeout")??;
    if hs.id != 0x00 {
        bail!("expected handshake");
    }
    let mut r = hs.reader();
    let protocol = r.varint()?;
    let host = crate::config::normalize_host(&r.string(255)?);
    let _port = r.u16()?;
    match r.varint()? {
        1 => status(&proxy, conn, protocol).await,
        2 | 3 => login(&proxy, conn, protocol, addr, host).await,
        n => bail!("unknown next state {n}"),
    }
}

async fn status(proxy: &Proxy, mut conn: Conn, protocol: i32) -> Result<()> {
    let supported = versions::ids(protocol).is_some();
    for _ in 0..2 {
        let p = timeout(Duration::from_secs(10), conn.read()).await??;
        match p.id {
            0x00 => {
                let cfg = proxy.cfg();
                let mut json = serde_json::json!({
                    "version": {
                        "name": format!("Sweep {}", versions::VERSION_RANGE),
                        "protocol": if supported { protocol } else { versions::MAX_PROTOCOL },
                    },
                    "players": {
                        "max": cfg.max_players,
                        "online": proxy.online(),
                        "sample": proxy.sample_players(),
                    },
                    "description": { "text": cfg.motd_text() },
                });
                if let Some(f) = &cfg.favicon_data {
                    json["favicon"] = f.clone().into();
                }
                let mut w = Writer::new();
                w.string(&json.to_string());
                conn.send(&w.packet(0x00)).await?;
            }
            0x01 => {
                conn.send(&p).await?; // pong: echo the payload
                return Ok(());
            }
            _ => bail!("unexpected status packet"),
        }
    }
    Ok(())
}

async fn login_disconnect(conn: &mut Conn, text: &Text, protocol: i32) -> Result<()> {
    let mut w = Writer::new();
    w.string(&text.to_json(protocol));
    conn.send(&w.packet(0x00)).await
}

async fn login(
    proxy: &Proxy,
    mut conn: Conn,
    protocol: i32,
    addr: SocketAddr,
    host: String,
) -> Result<()> {
    let start = timeout(Duration::from_secs(10), conn.read()).await??;
    let Some(ids) = versions::ids(protocol) else {
        return login_disconnect(&mut conn, &messages::unsupported_version(), protocol).await;
    };
    if start.id != 0x00 {
        bail!("expected login start");
    }
    let mut r = start.reader();
    let name = r.string(16)?;
    if !auth::valid_username(&name) {
        return login_disconnect(&mut conn, &messages::invalid_username(), protocol).await;
    }

    let cfg = proxy.cfg();
    let profile = if cfg.online_mode {
        match authenticate(proxy, &mut conn, &name, protocol).await {
            Ok(p) => p,
            Err(e) => {
                tracing::info!("{name} ({addr}) failed to authenticate: {e:#}");
                let _ = login_disconnect(&mut conn, &messages::auth_failed(), protocol).await;
                return Ok(());
            }
        }
    } else {
        Profile {
            uuid: auth::offline_uuid(&name),
            name: name.clone(),
            properties: vec![],
        }
    };

    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let already_online = {
        use std::collections::hash_map::Entry;
        let mut players = proxy.players.lock().unwrap();
        match players.entry(profile.uuid) {
            Entry::Occupied(_) => true,
            Entry::Vacant(v) => {
                v.insert(PlayerEntry {
                    name: profile.name.clone(),
                    server: String::new(),
                    control: control_tx,
                });
                false
            }
        }
    };
    if already_online {
        return login_disconnect(&mut conn, &messages::already_connected(), protocol).await;
    }
    let _guard = OnlineGuard(proxy, profile.uuid);

    let threshold = cfg.compression_threshold;
    if threshold >= 0 {
        let mut w = Writer::new();
        w.varint(threshold);
        conn.send(&w.packet(0x03)).await?;
        conn.set_compression(threshold);
    }

    let mut w = Writer::new();
    w.uuid(&profile.uuid)
        .string(&profile.name)
        .varint(profile.properties.len() as i32);
    for prop in &profile.properties {
        w.string(&prop.name).string(&prop.value);
        match &prop.signature {
            Some(s) => w.bool(true).string(s),
            None => w.bool(false),
        };
    }
    if protocol == p::V1_20_5 || protocol == p::V1_21 {
        w.bool(false); // strict error handling
    }
    if protocol >= p::V26_2 {
        w.uuid(&proxy.session_id);
    }
    conn.send(&w.packet(0x02)).await?;

    loop {
        let p = timeout(Duration::from_secs(10), conn.read()).await??;
        if p.id == 0x03 {
            break; // Login Acknowledged: client is now in the configuration state
        }
    }

    tracing::info!(
        "{} ({}, {}) connected",
        profile.name,
        addr,
        versions::name(protocol)
    );
    let player = Player {
        profile,
        addr,
        protocol,
    };
    let Conn { reader, writer } = conn;
    let (client_task, client_rx) = spawn_reader(reader);

    let mut session = Session {
        proxy,
        ids,
        player,
        host,
        client: writer,
        client_rx,
        _client_task: client_task,
        control_rx,
        backend: None,
        state: State::Config,
        client_info: None,
        brand: None,
        errors: Vec::new(),
        known_packs: None,
        config_hash: Sha256::new(),
        client_registries: None,
        leftovers: Leftovers::default(),
        settings_sent: false,
        pending_to_client: Vec::new(),
        swallow_known_packs: false,
        play: packets::play_packets(protocol).map(|pp| PlayTables {
            pp,
            cb: LayoutTable::new(pp.cb_entity),
            sb: LayoutTable::new(pp.sb_entity),
        }),
        entity_map: EntityMap::default(),
        world: WorldTracker::default(),
        swap_pending: false,
    };
    let result = session.run().await;
    tracing::info!("{} disconnected", session.player.profile.name);
    result
}

async fn authenticate(
    proxy: &Proxy,
    conn: &mut Conn,
    name: &str,
    protocol: i32,
) -> Result<Profile> {
    let mut token = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut token);
    let mut w = Writer::new();
    w.string("")
        .byte_array(&proxy.keys.public_der)
        .byte_array(&token);
    if protocol >= p::V1_20_5 {
        w.bool(true); // should authenticate
    }
    conn.send(&w.packet(0x01)).await?;

    let resp = timeout(Duration::from_secs(30), conn.read()).await??;
    if resp.id != 0x01 {
        bail!("expected encryption response");
    }
    let mut r = resp.reader();
    let secret = proxy.keys.decrypt(r.byte_array(256)?)?;
    let echoed = proxy.keys.decrypt(r.byte_array(256)?)?;
    if echoed != token {
        bail!("verify token mismatch");
    }
    let secret: [u8; 16] = secret.try_into().ok().context("bad shared secret length")?;
    conn.enable_encryption(&secret);

    let hash = auth::server_hash(&secret, &proxy.keys.public_der);
    let profile = auth::has_joined(&proxy.http, name, &hash).await?;
    Ok(profile)
}

/// Aborts the reader task when dropped, closing that half of the socket.
struct TaskGuard(JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Moves a reader into its own task so reads are cancel-safe inside `select!`.
/// The channel closes when the peer disconnects or sends garbage.
fn spawn_reader(mut reader: PacketReader) -> (TaskGuard, mpsc::Receiver<Packet>) {
    let (tx, rx) = mpsc::channel(256);
    let task = tokio::spawn(async move {
        loop {
            match reader.read().await {
                Ok(Some(p)) => {
                    if tx.send(p).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    tracing::debug!("read error: {e:#}");
                    return;
                }
            }
        }
    });
    (TaskGuard(task), rx)
}

struct Backend {
    name: String,
    writer: PacketWriter,
    rx: mpsc::Receiver<Packet>,
    _task: TaskGuard,
    /// Set once the backend sent a kick, so its disconnect isn't treated as a crash.
    kicked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Client and backend are in the configuration phase.
    Config,
    /// Client and backend are playing.
    Play,
    /// We told the client to reconfigure for a new backend and wait for its acknowledgement.
    Switching,
}

enum Flow {
    Continue,
    Stop,
}

struct Session<'a> {
    proxy: &'a Proxy,
    ids: Ids,
    player: Player,
    host: String,
    client: PacketWriter,
    client_rx: mpsc::Receiver<Packet>,
    _client_task: TaskGuard,
    control_rx: mpsc::UnboundedReceiver<Control>,
    backend: Option<Backend>,
    state: State,
    /// Last Client Information payload, replayed to new backends.
    client_info: Option<Vec<u8>>,
    /// The client's `minecraft:brand` plugin message payload, replayed to new backends.
    brand: Option<Vec<u8>>,
    /// Why each server failed in the most recent `connect_first`.
    errors: Vec<String>,
    /// The client's answer to Select Known Packs, reused for seamless switches.
    known_packs: Option<Vec<u8>>,
    /// Running hash of registry/tag/feature packets in the current configuration phase.
    config_hash: Sha256,
    /// Hash of the registries the client currently has (set when configuration ends).
    client_registries: Option<[u8; 32]>,
    /// Tab entries, boss bars etc. to clear when leaving a server.
    leftovers: Leftovers,
    /// A seamless attempt already sent the client's settings to the new backend.
    settings_sent: bool,
    /// Backend configuration packets to give the client once it re-enters configuration.
    pending_to_client: Vec<Packet>,
    /// The backend already got a Known Packs answer from us; don't forward the client's.
    swallow_known_packs: bool,
    /// Packet tables for screen-free switching (None for versions minecraft-data lacks).
    play: Option<PlayTables>,
    /// Swaps the player's entity id between what the client and the server use.
    entity_map: EntityMap,
    /// Chunks, entities etc. the client has, to clear on a screen-free switch.
    world: WorldTracker,
    /// The new backend's Login packet should be turned into a world swap.
    swap_pending: bool,
}

struct PlayTables {
    pp: &'static PlayPackets,
    cb: LayoutTable,
    sb: LayoutTable,
}

enum Seamless {
    /// The new backend is in play; its Login packet will move the client over.
    Done,
    /// Can't switch seamlessly: reconfigure the client and replay these packets.
    Fallback(Vec<Packet>),
}

/// Registry data, tags and feature flags: what must match for a seamless switch.
fn hash_registry_packet(ids: &Ids, hash: &mut Sha256, p: &Packet) {
    if p.id == ids.cfg_cb_registry || p.id == ids.cfg_cb_tags || p.id == ids.cfg_cb_feature_flags {
        // Servers send tags in hash-map order, which differs between runs: compare them
        // sorted. Registry entries are positional (their index is their network id), so
        // those are compared byte for byte.
        let canonical = if p.id == ids.cfg_cb_tags {
            canonical_tags(&p.data).ok()
        } else if p.id == ids.cfg_cb_registry {
            canonical_registry(&p.data).ok()
        } else {
            None
        };
        let data = canonical.as_deref().unwrap_or(&p.data);
        hash.update(p.id.to_be_bytes());
        hash.update((data.len() as u64).to_be_bytes());
        hash.update(data);
    }
}

/// Registry Data with every NBT compound's keys sorted (servers write them in hash-map
/// order). Entry order is kept: it defines the network ids.
fn canonical_registry(data: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(data);
    let mut w = Writer::new();
    w.string(&r.string(32767)?);
    let n = r.varint()?;
    w.varint(n);
    for _ in 0..n {
        w.string(&r.string(32767)?);
        let has_data = r.bool()?;
        w.bool(has_data);
        if has_data {
            let tag = r.bytes(1)?[0];
            w.bytes(&[tag]);
            crate::world::canonical_nbt(&mut r, tag, &mut w.0, 0)?;
        }
    }
    Ok(w.0)
}

/// The Update Tags payload with registries, tags and entries sorted.
fn canonical_tags(data: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(data);
    let mut registries = Vec::new();
    for _ in 0..r.varint()? {
        let registry = r.string(32767)?;
        let mut tags = Vec::new();
        for _ in 0..r.varint()? {
            let name = r.string(32767)?;
            let n = r.varint()?;
            let mut entries = Vec::with_capacity(n.max(0) as usize);
            for _ in 0..n {
                entries.push(r.varint()?);
            }
            entries.sort_unstable();
            tags.push((name, entries));
        }
        tags.sort();
        registries.push((registry, tags));
    }
    registries.sort();
    let mut w = Writer::new();
    for (registry, tags) in registries {
        w.string(&registry).varint(tags.len() as i32);
        for (name, entries) in tags {
            w.string(&name).varint(entries.len() as i32);
            for e in entries {
                w.varint(e);
            }
        }
    }
    Ok(w.0)
}

impl Session<'_> {
    async fn run(&mut self) -> Result<()> {
        let cfg = self.proxy.cfg();
        let tries = cfg.servers_for(&self.host);
        if !self.connect_first(&tries, None).await? {
            let msg = messages::no_server(&self.errors);
            self.disconnect(&msg).await?;
            return Ok(());
        }
        let first = self.current();
        if cfg
            .forced_hosts
            .get(&self.host)
            .is_some_and(|list| list.contains(&first))
        {
            tracing::info!(
                "{} -> {} (forced host {})",
                self.player.profile.name,
                first,
                self.host
            );
        } else {
            tracing::info!("{} -> {}", self.player.profile.name, first);
        }

        loop {
            let backend = self
                .backend
                .as_mut()
                .expect("backend present while running");
            let switching = self.state == State::Switching;
            let flow = tokio::select! {
                p = self.client_rx.recv() => match p {
                    Some(p) => self.on_client(p).await?,
                    None => Flow::Stop,
                },
                p = backend.rx.recv(), if !switching => match p {
                    Some(p) => self.on_backend(p).await?,
                    None => self.on_backend_closed().await?,
                },
                Some(c) = self.control_rx.recv() => self.on_control(c).await?,
            };
            if let Flow::Stop = flow {
                return Ok(());
            }
        }
    }

    async fn on_control(&mut self, c: Control) -> Result<Flow> {
        match c {
            Control::Send(server) => {
                if self.state != State::Play {
                    tracing::info!(
                        "{} is changing servers, ignoring send",
                        self.player.profile.name
                    );
                } else {
                    self.switch_to(&server).await?;
                }
                Ok(Flow::Continue)
            }
            Control::Kick(text) => {
                self.disconnect(&text).await?;
                Ok(Flow::Stop)
            }
            Control::Message(text) => {
                self.message(&text).await?;
                Ok(Flow::Continue)
            }
        }
    }

    // ---------------------------------------------------------------- client -> backend

    async fn on_client(&mut self, p: Packet) -> Result<Flow> {
        let ids = self.ids;
        match self.state {
            State::Config => {
                if p.id == ids.cfg_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.cfg_sb_plugin {
                    let mut r = p.reader();
                    if r.string(32767).is_ok_and(|c| c == "minecraft:brand") {
                        self.brand = Some(p.data.clone());
                    }
                } else if Some(p.id) == ids.cfg_sb_known_packs {
                    self.known_packs = Some(p.data.clone());
                    if std::mem::take(&mut self.swallow_known_packs) {
                        return Ok(Flow::Continue);
                    }
                } else if p.id == ids.cfg_sb_finish_ack {
                    self.state = State::Play;
                    self.client_registries =
                        Some(std::mem::take(&mut self.config_hash).finalize().into());
                }
            }
            State::Play => {
                if let Some(t) = &self.play
                    && let Some(layout) = t.sb.get(p.id)
                {
                    let mut p = p;
                    swap::rewrite(&mut p, layout, &self.entity_map);
                    self.send_backend(&p).await?;
                    return Ok(Flow::Continue);
                }
                if p.id == ids.play_sb_config_ack {
                    self.state = State::Config;
                    self.config_hash = Sha256::new();
                    self.world.reset();
                } else if p.id == ids.play_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.play_sb_signed_command
                    || Some(p.id) == ids.play_sb_unsigned_command
                {
                    if self.try_proxy_command(&p).await? {
                        return Ok(Flow::Continue);
                    }
                } else if p.id == ids.play_sb_suggestions_request && self.try_suggest(&p).await? {
                    return Ok(Flow::Continue);
                }
            }
            State::Switching => {
                if p.id == ids.play_sb_config_ack {
                    self.state = State::Config;
                    self.config_hash = Sha256::new();
                    self.world.reset();
                    if !std::mem::take(&mut self.settings_sent) {
                        self.replay_client_settings().await?;
                    }
                    for p in std::mem::take(&mut self.pending_to_client) {
                        hash_registry_packet(&ids, &mut self.config_hash, &p);
                        self.client.write(&p).await?;
                    }
                }
                // Anything else is play traffic meant for the old server.
                return Ok(Flow::Continue);
            }
        }
        self.send_backend(&p).await?;
        Ok(Flow::Continue)
    }

    async fn send_backend(&mut self, p: &Packet) -> Result<()> {
        if let Some(b) = &mut self.backend {
            // A write failure means the backend is gone; its reader will report it.
            let _ = b.writer.write(p).await;
        }
        Ok(())
    }

    async fn replay_client_settings(&mut self) -> Result<()> {
        if let Some(info) = self.client_info.clone() {
            self.send_backend(&Packet::new(self.ids.cfg_sb_client_info, info))
                .await?;
        }
        if let Some(brand) = self.brand.clone() {
            self.send_backend(&Packet::new(self.ids.cfg_sb_plugin, brand))
                .await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- backend -> client

    async fn on_backend(&mut self, mut p: Packet) -> Result<Flow> {
        match self.state {
            State::Config => hash_registry_packet(&self.ids, &mut self.config_hash, &p),
            State::Play => {
                if self.play_packet_from_backend(&mut p).await? {
                    return Ok(Flow::Continue);
                }
                self.leftovers.observe(&self.ids, self.player.protocol, &p);
            }
            State::Switching => {}
        }
        if self.state == State::Play && p.id == self.ids.play_cb_disconnect {
            // Kicked: try to move the player to a fallback server instead.
            let reason = p.data.clone();
            let from = self
                .backend
                .as_ref()
                .map(|b| b.name.clone())
                .unwrap_or_default();
            let tries = self.proxy.cfg().try_servers.clone();
            tracing::info!("{} was kicked from {from}", self.player.profile.name);
            if self.connect_first(&tries, Some(&from)).await? {
                let to = self.current();
                self.message(&messages::kicked(&from, &reason, self.player.protocol, &to))
                    .await?;
                self.switch_client().await?;
                return Ok(Flow::Continue);
            }
            if let Some(b) = &mut self.backend {
                b.kicked = true;
            }
        } else if self.state == State::Play && p.id == self.ids.play_cb_commands {
            if let Some(data) = commands::inject_server_command(&p.data) {
                self.client.write(&Packet::new(p.id, data)).await?;
                return Ok(Flow::Continue);
            }
            tracing::debug!("unexpected command tree shape; /server will not tab-complete");
        } else if self.state == State::Config
            && p.id == self.ids.cfg_cb_disconnect
            && let Some(b) = &mut self.backend
        {
            b.kicked = true;
        }
        self.client.write(&p).await?;
        Ok(Flow::Continue)
    }

    /// Entity id rewriting and world tracking for a clientbound play packet.
    /// Returns true if the packet was consumed (a Login turned into a world swap).
    async fn play_packet_from_backend(&mut self, p: &mut Packet) -> Result<bool> {
        let Some(t) = &self.play else {
            return Ok(false);
        };
        let pp = t.pp;
        let protocol = self.player.protocol;
        if Some(p.id) == pp.cb_login {
            let login = swap::parse_login(&p.data, protocol)?;
            if std::mem::take(&mut self.swap_pending)
                && self.world.dimension.as_ref() == Some(&login.dimension)
            {
                let client_id = self.entity_map.client;
                for out in self.world.swap_packets(pp, protocol, client_id, &login)? {
                    self.client.write(&out).await?;
                }
                self.entity_map = EntityMap {
                    client: client_id,
                    server: login.entity_id,
                };
                if let Some(loaded) = pp.sb_player_loaded {
                    self.send_backend(&Packet::new(loaded, vec![])).await?;
                }
                tracing::debug!(
                    "{}: screen-free switch, entity id {} -> {}",
                    self.player.profile.name,
                    login.entity_id,
                    client_id
                );
                return Ok(true);
            }
            // A real Login reaches the client: it now uses the server's id.
            self.entity_map = EntityMap::identity(login.entity_id);
        } else if let Some(layout) = t.cb.get(p.id) {
            swap::rewrite(p, layout, &self.entity_map);
        }
        self.world.observe(pp, protocol, self.entity_map.client, p);
        Ok(false)
    }

    async fn on_backend_closed(&mut self) -> Result<Flow> {
        let backend = self.backend.take().expect("backend present");
        if backend.kicked {
            return Ok(Flow::Stop); // the kick was forwarded to the client
        }
        tracing::info!(
            "{} lost connection to {}",
            self.player.profile.name,
            backend.name
        );
        if self.state == State::Play {
            let tries = self.proxy.cfg().try_servers.clone();
            if self.connect_first(&tries, Some(&backend.name)).await? {
                let to = self.current();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                self.switch_client().await?;
                return Ok(Flow::Continue);
            }
        }
        self.disconnect(&messages::lost_connection(&backend.name))
            .await?;
        Ok(Flow::Stop)
    }

    // ---------------------------------------------------------------- switching

    /// Connects to the first reachable server in `names` (skipping `except`) and makes it
    /// the pending backend. Servers known to be offline are tried last.
    /// Returns false if none could be reached.
    async fn connect_first(&mut self, names: &[String], except: Option<&str>) -> Result<bool> {
        self.errors.clear();
        let mut candidates: Vec<&String> = names
            .iter()
            .filter(|n| Some(n.as_str()) != except)
            .collect();
        {
            let statuses = self.proxy.statuses.lock().unwrap();
            candidates.sort_by_key(|name| {
                statuses
                    .get(name.as_str())
                    .is_some_and(ping::Status::is_offline)
            });
        }
        for name in candidates {
            match self.open_backend(name).await {
                Ok(b) => {
                    self.backend = Some(b);
                    self.track_server();
                    return Ok(true);
                }
                Err(e) => {
                    tracing::warn!(
                        "{} could not connect to {name}: {e:#}",
                        self.player.profile.name
                    );
                    self.errors.push(format!("{name}: {e:#}"));
                }
            }
        }
        Ok(false)
    }

    async fn open_backend(&self, name: &str) -> Result<Backend> {
        let cfg = self.proxy.cfg();
        let addr = cfg.servers.get(name).context("unknown server")?;
        let conn = backend::connect(&cfg, addr, &self.player).await?;
        let Conn { reader, writer } = conn;
        let (task, rx) = spawn_reader(reader);
        Ok(Backend {
            name: name.to_owned(),
            writer,
            rx,
            _task: task,
            kicked: false,
        })
    }

    /// The new backend is in place (logged in, in configuration): move the client to it.
    async fn switch_client(&mut self) -> Result<()> {
        for p in self.leftovers.cleanup(&self.ids, self.player.protocol) {
            self.client.write(&p).await?;
        }
        if self.proxy.cfg().seamless_switch {
            match self.seamless().await? {
                Seamless::Done => {
                    // Turn the backend's Login into a world swap, if the client's world allows.
                    self.swap_pending = self.play.is_some() && self.world.dimension.is_some();
                    return Ok(());
                }
                Seamless::Fallback(packets) => {
                    tracing::info!(
                        "{}: seamless switch not possible, reconfiguring",
                        self.player.profile.name
                    );
                    self.settings_sent = true;
                    self.swallow_known_packs = packets
                        .iter()
                        .any(|p| Some(p.id) == self.ids.cfg_cb_known_packs);
                    self.pending_to_client = packets;
                }
            }
        }
        self.client
            .write(&Packet::new(self.ids.play_cb_start_config, vec![]))
            .await?;
        self.state = State::Switching;
        self.swap_pending = false;
        Ok(())
    }

    /// Runs the new backend's configuration phase without the client. If it sends the
    /// same registries the client already has, the client can stay in play and simply
    /// receive the backend's Login packet: no reconfiguration, no loading screen.
    async fn seamless(&mut self) -> Result<Seamless> {
        let ids = self.ids;
        let Some(expected) = self.client_registries else {
            return Ok(Seamless::Fallback(vec![]));
        };
        self.replay_client_settings().await?;
        let known_packs = self.known_packs.clone();
        let backend = self.backend.as_mut().expect("backend present");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut hash = Sha256::new();
        let mut buffered = Vec::new();
        loop {
            let p = match tokio::time::timeout_at(deadline, backend.rx.recv()).await {
                Err(_) => {
                    tracing::debug!("seamless: timed out waiting for the backend's configuration");
                    return Ok(Seamless::Fallback(buffered));
                }
                Ok(None) => return Ok(Seamless::Done), // gone: the main loop reports it
                Ok(Some(p)) => p,
            };
            let w = &mut backend.writer;
            if p.id == ids.cfg_cb_keepalive {
                let _ = w.write(&Packet::new(ids.cfg_sb_keepalive, p.data)).await;
            } else if p.id == ids.cfg_cb_ping {
                let _ = w.write(&Packet::new(ids.cfg_sb_pong, p.data)).await;
            } else if Some(p.id) == ids.cfg_cb_known_packs {
                let answer = known_packs.clone().unwrap_or_else(|| p.data.clone());
                let _ = w
                    .write(&Packet::new(ids.cfg_sb_known_packs.unwrap(), answer))
                    .await;
                // Kept in case we fall back: the client must see the request too, since the
                // registry data that follows depends on it. Its answer is then swallowed.
                buffered.push(p);
            } else if Some(p.id) == ids.cfg_cb_cookie_request {
                let key = p.reader().string(32767)?;
                let mut resp = Writer::new();
                resp.string(&key).bool(false);
                let _ = w
                    .write(&resp.packet(ids.cfg_sb_cookie_response.unwrap()))
                    .await;
            } else if p.id == ids.cfg_cb_finish {
                let got: [u8; 32] = hash.finalize().into();
                if got == expected {
                    let _ = w.write(&Packet::new(ids.cfg_sb_finish_ack, vec![])).await;
                    return Ok(Seamless::Done);
                }
                let ids_seen: Vec<String> = buffered
                    .iter()
                    .map(|p| format!("0x{:02X}({})", p.id, p.data.len()))
                    .collect();
                tracing::debug!(
                    "seamless: registries differ; backend sent {}",
                    ids_seen.join(" ")
                );
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else if p.id == ids.cfg_cb_disconnect {
                backend.kicked = true;
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else if p.id == ids.cfg_cb_resource_pack
                || Some(p.id) == ids.cfg_cb_show_dialog
                || Some(p.id) == ids.cfg_cb_code_of_conduct
            {
                // Needs the player to answer: let the real client handle the configuration.
                tracing::debug!("seamless: backend sent interactive packet 0x{:02X}", p.id);
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else {
                hash_registry_packet(&ids, &mut hash, &p);
                buffered.push(p);
            }
        }
    }

    async fn switch_to(&mut self, target: &str) -> Result<()> {
        let current = self.current();
        if !self.proxy.cfg().servers.contains_key(target) {
            return self.message(&messages::unknown_server(target)).await;
        }
        if current == target {
            return self.message(&messages::already_on(target)).await;
        }
        self.message(&messages::connecting(target)).await?;
        match self.open_backend(target).await {
            Ok(b) => {
                tracing::info!(
                    "{} switched {current} -> {target}",
                    self.player.profile.name
                );
                self.backend = Some(b); // drops (disconnects) the old backend
                self.track_server();
                self.switch_client().await
            }
            Err(e) => {
                self.message(&messages::connect_failed(target, &format!("{e:#}")))
                    .await
            }
        }
    }

    // ---------------------------------------------------------------- commands

    /// Handles proxy commands. Returns true if the command was consumed.
    async fn try_proxy_command(&mut self, p: &Packet) -> Result<bool> {
        let mut r = p.reader();
        let command = r.string(32767)?;
        let mut args = command.split_whitespace();
        if args.next() != Some("server") {
            return Ok(false);
        }
        if p.id == self.ids.play_sb_signed_command {
            self.acknowledge_chat(&mut r).await?;
        }
        match args.next() {
            Some(target) => self.switch_to(target).await?,
            None => {
                let cfg = self.proxy.cfg();
                let entries: Vec<messages::ServerEntry<'_>> = cfg
                    .servers
                    .keys()
                    .map(|name| messages::ServerEntry {
                        name,
                        players: self.proxy.server_players(name),
                        offline: self.proxy.status(name).is_some_and(|s| s.is_offline()),
                    })
                    .collect();
                let msg = messages::server_list(&self.current(), &entries);
                self.message(&msg).await?;
            }
        }
        Ok(true)
    }

    /// Answers tab-completion for `/server <name>`. Returns true if handled.
    async fn try_suggest(&mut self, p: &Packet) -> Result<bool> {
        let mut r = p.reader();
        let transaction = r.varint()?;
        let text = r.string(32500)?;
        let Some(arg) = text.strip_prefix("/server ") else {
            return Ok(false);
        };
        let start = text.len() - arg.len();
        let current = self.current();
        let cfg = self.proxy.cfg();
        let matches: Vec<&String> = if arg.contains(' ') {
            vec![]
        } else {
            let arg = arg.to_lowercase();
            cfg.servers
                .keys()
                .filter(|n| n.to_lowercase().starts_with(&arg))
                .collect()
        };
        let mut w = Writer::new();
        w.varint(transaction)
            .varint(start as i32)
            .varint(arg.len() as i32)
            .varint(matches.len() as i32);
        for name in matches {
            let offline = self.proxy.status(name).is_some_and(|s| s.is_offline());
            let tooltip = messages::suggestion_tooltip(*name == current, offline)
                .encode(self.player.protocol);
            w.string(name).bool(true).bytes(&tooltip);
        }
        self.client
            .write(&w.packet(self.ids.play_cb_suggestions))
            .await?;
        Ok(true)
    }

    fn current(&self) -> String {
        self.backend
            .as_ref()
            .map(|b| b.name.clone())
            .unwrap_or_default()
    }

    fn track_server(&self) {
        let server = self.current();
        if let Some(entry) = self
            .proxy
            .players
            .lock()
            .unwrap()
            .get_mut(&self.player.profile.uuid)
        {
            entry.server = server;
        }
    }

    /// The backend tracks which chat messages the client has seen; when we swallow a
    /// signed command we forward its acknowledgement so that tracking stays in sync.
    async fn acknowledge_chat(&mut self, r: &mut Reader<'_>) -> Result<()> {
        r.i64()?; // timestamp
        r.i64()?; // salt
        let signatures = r.varint()?;
        for _ in 0..signatures {
            r.string(16)?;
            r.bytes(256)?;
        }
        let offset = r.varint()?;
        if offset > 0 {
            let mut w = Writer::new();
            w.varint(offset);
            self.send_backend(&w.packet(self.ids.play_sb_chat_ack))
                .await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- output

    async fn message(&mut self, text: &Text) -> Result<()> {
        if self.state != State::Play {
            return Ok(());
        }
        let data = with_overlay(text.encode(self.player.protocol));
        self.client
            .write(&Packet::new(self.ids.play_cb_system_chat, data))
            .await
    }

    async fn disconnect(&mut self, text: &Text) -> Result<()> {
        let id = match self.state {
            State::Config => self.ids.cfg_cb_disconnect,
            State::Play | State::Switching => self.ids.play_cb_disconnect,
        };
        let _ = self
            .client
            .write(&Packet::new(id, text.encode(self.player.protocol)))
            .await;
        Ok(())
    }
}

/// System chat payload: component followed by the "overlay" (action bar) flag.
fn with_overlay(mut component: Vec<u8>) -> Vec<u8> {
    component.push(0);
    component
}
