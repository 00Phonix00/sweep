//! Multi-bot benchmark load generator for Sweep and Velocity (1.21.11 / protocol 774, offline mode).
//!
//! Usage:
//!   cargo run --release --example swarm -- <addr> <count> [--ramp <per_sec>] [--duration <secs>] [--switch <server_a,server_b> --switch-every <secs>]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use sweep::codec::Conn;
use sweep::protocol::{Packet, Writer, write_varint};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::sleep_until;

const PROTO: i32 = 774; // 1.21.11

mod id {
    // login, clientbound / serverbound
    pub const LOGIN_DISCONNECT: i32 = 0x00;
    pub const LOGIN_ENCRYPTION_REQUEST: i32 = 0x01;
    pub const LOGIN_SUCCESS: i32 = 0x02;
    pub const LOGIN_SET_COMPRESSION: i32 = 0x03;
    pub const LOGIN_PLUGIN_REQUEST: i32 = 0x04;
    pub const LOGIN_SB_START: i32 = 0x00;
    pub const LOGIN_SB_PLUGIN_RESPONSE: i32 = 0x02;
    pub const LOGIN_SB_ACK: i32 = 0x03;

    // configuration, clientbound
    pub const CFG_COOKIE_REQUEST: i32 = 0x00;
    pub const CFG_DISCONNECT: i32 = 0x02;
    pub const CFG_FINISH: i32 = 0x03;
    pub const CFG_KEEPALIVE: i32 = 0x04;
    pub const CFG_PING: i32 = 0x05;
    pub const CFG_KNOWN_PACKS: i32 = 0x0E;
    pub const CFG_CODE_OF_CONDUCT: i32 = 0x13;
    // configuration, serverbound
    pub const CFG_SB_CLIENT_INFO: i32 = 0x00;
    pub const CFG_SB_COOKIE_RESPONSE: i32 = 0x01;
    pub const CFG_SB_PLUGIN: i32 = 0x02;
    pub const CFG_SB_FINISH_ACK: i32 = 0x03;
    pub const CFG_SB_KEEPALIVE: i32 = 0x04;
    pub const CFG_SB_PONG: i32 = 0x05;
    pub const CFG_SB_KNOWN_PACKS: i32 = 0x07;
    pub const CFG_SB_ACCEPT_COC: i32 = 0x09;

    // play, clientbound
    pub const PLAY_COMMANDS: i32 = 0x10;
    pub const PLAY_DISCONNECT: i32 = 0x20;
    pub const PLAY_GAME_EVENT: i32 = 0x26;
    pub const PLAY_KEEPALIVE: i32 = 0x2B;
    pub const PLAY_LOGIN: i32 = 0x30;
    pub const PLAY_POSITION: i32 = 0x46;
    pub const PLAY_RESPAWN: i32 = 0x50;
    pub const PLAY_SIMULATION_DISTANCE: i32 = 0x6D;
    pub const PLAY_START_CONFIG: i32 = 0x74;
    // play, serverbound
    pub const PLAY_SB_TELEPORT_CONFIRM: i32 = 0x00;
    pub const PLAY_SB_COMMAND: i32 = 0x06;
    pub const PLAY_SB_CONFIG_ACK: i32 = 0x0F;
    pub const PLAY_SB_KEEPALIVE: i32 = 0x1B;
}

struct Args {
    addr: String,
    host: String,
    port: u16,
    count: usize,
    ramp: Option<f64>,
    duration: Option<Duration>,
    switch: Option<(String, String)>,
    switch_every: Duration,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut raw = std::env::args().skip(1);
        let mut positional = Vec::new();
        let mut ramp: Option<f64> = None;
        let mut duration: Option<Duration> = None;
        let mut switch: Option<(String, String)> = None;
        let mut switch_every: Option<u64> = None;

        while let Some(arg) = raw.next() {
            if arg == "-h" || arg == "--help" {
                print_usage();
                std::process::exit(0);
            }
            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
                _ => (arg.as_str(), None),
            };
            let next_val = |inline: Option<String>, it: &mut std::iter::Skip<std::env::Args>| {
                inline
                    .or_else(|| it.next())
                    .with_context(|| format!("missing value for {flag}"))
            };
            match flag {
                "--ramp" => {
                    let v: f64 = next_val(inline_val, &mut raw)?
                        .parse()
                        .context("invalid --ramp value")?;
                    ensure!(v.is_finite() && v >= 0.0, "--ramp must be >= 0");
                    ramp = Some(v);
                }
                "--duration" => {
                    let v: u64 = next_val(inline_val, &mut raw)?
                        .parse()
                        .context("invalid --duration value")?;
                    ensure!(v > 0, "--duration must be > 0");
                    duration = Some(Duration::from_secs(v));
                }
                "--switch" => {
                    let v = next_val(inline_val, &mut raw)?;
                    let (a, b) = v
                        .split_once(',')
                        .context("--switch requires <server_a,server_b>")?;
                    let (a, b) = (a.trim(), b.trim());
                    ensure!(!a.is_empty() && !b.is_empty(), "empty server in --switch");
                    switch = Some((a.to_string(), b.to_string()));
                }
                "--switch-every" => {
                    let v: u64 = next_val(inline_val, &mut raw)?
                        .parse()
                        .context("invalid --switch-every value")?;
                    ensure!(v > 0, "--switch-every must be > 0");
                    switch_every = Some(v);
                }
                _ if flag.starts_with('-') => bail!("unknown option: {arg}"),
                _ => positional.push(arg),
            }
        }

        if switch_every.is_some() && switch.is_none() {
            bail!("--switch-every requires --switch <server_a,server_b>");
        }
        if positional.len() != 2 {
            print_usage();
            bail!("expected <addr> <count>");
        }
        let addr = positional.remove(0);
        let (addr_host, port_str) = addr
            .rsplit_once(':')
            .context("<addr> must be <host:port>")?;
        let port: u16 = port_str.parse().context("invalid port in <addr>")?;
        let host = std::env::var("HOST")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| addr_host.to_string());
        let count: usize = positional.remove(0).parse().context("invalid <count>")?;
        ensure!(count > 0, "<count> must be > 0");

        Ok(Self {
            addr,
            host,
            port,
            count,
            ramp,
            duration,
            switch,
            switch_every: Duration::from_secs(switch_every.unwrap_or(10)),
        })
    }
}

fn print_usage() {
    eprintln!(
        "Usage: swarm <addr> <count> [--ramp <per_sec>] [--duration <secs>] [--switch <server_a,server_b> --switch-every <secs>]"
    );
}

#[derive(Default)]
struct Stats {
    connected: AtomicUsize,
    joined: AtomicUsize,
    failed: AtomicUsize,
    switches: AtomicU64,
    join_ns_sum: AtomicU64,
    join_count: AtomicU64,
}

impl Stats {
    fn print_line(&self, elapsed: Duration) {
        let connected = self.connected.load(Ordering::Relaxed);
        let joined = self.joined.load(Ordering::Relaxed);
        let failed = self.failed.load(Ordering::Relaxed);
        let switches = self.switches.load(Ordering::Relaxed);
        let join_count = self.join_count.load(Ordering::Relaxed);
        let avg_join_ms = if join_count > 0 {
            (self.join_ns_sum.load(Ordering::Relaxed) as f64 / 1_000_000.0) / join_count as f64
        } else {
            0.0
        };
        println!(
            "[{:6.1}s] connected={connected} joined={joined} failed={failed} switches={switches} avg_join_ms={avg_join_ms:.1}",
            elapsed.as_secs_f64()
        );
    }
}

struct SharedConfig {
    addr: String,
    host: String,
    port: u16,
    switch_pkts: Option<[Packet; 2]>,
    switch_every: Duration,
}

/// Decrements live connection/join gauges when a bot task exits so stats stay accurate.
struct BotGuard<'a> {
    stats: &'a Stats,
    connected: bool,
    joined: bool,
}

impl Drop for BotGuard<'_> {
    fn drop(&mut self) {
        if self.joined {
            self.stats.joined.fetch_sub(1, Ordering::Relaxed);
        }
        if self.connected {
            self.stats.connected.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse()?;
    let switch_pkts = args.switch.map(|(a, b)| {
        let mut wa = Writer::new();
        wa.string(&format!("server {a}"));
        let mut wb = Writer::new();
        wb.string(&format!("server {b}"));
        [
            wa.packet(id::PLAY_SB_COMMAND),
            wb.packet(id::PLAY_SB_COMMAND),
        ]
    });

    let cfg = Arc::new(SharedConfig {
        addr: args.addr,
        host: args.host,
        port: args.port,
        switch_pkts,
        switch_every: args.switch_every,
    });
    let stats = Arc::new(Stats::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let t0 = Instant::now();
    let deadline = args.duration.map(|d| tokio::time::Instant::now() + d);
    let ramp_rate = args.ramp.filter(|&r| r > 0.0);
    let mut spawned = 0usize;
    let mut tasks = JoinSet::new();

    if ramp_rate.is_none() {
        for idx in 1..=args.count {
            spawn_bot(&mut tasks, idx, &cfg, &stats, &shutdown_rx);
        }
        spawned = args.count;
    }

    let start_tokio = tokio::time::Instant::now();
    let mut next_spawn = start_tokio;
    let mut status_tick =
        tokio::time::interval_at(start_tokio + Duration::from_secs(5), Duration::from_secs(5));
    status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = sleep_until(next_spawn), if spawned < args.count => {
                if let Some(rate) = ramp_rate {
                    let target = ((t0.elapsed().as_secs_f64() * rate).floor() as usize + 1)
                        .min(args.count);
                    while spawned < target {
                        spawned += 1;
                        spawn_bot(&mut tasks, spawned, &cfg, &stats, &shutdown_rx);
                    }
                    if spawned < args.count {
                        next_spawn = start_tokio
                            + Duration::from_secs_f64(spawned as f64 / rate);
                    }
                }
            }
            _ = status_tick.tick() => {
                stats.print_line(t0.elapsed());
            }
            _ = async {
                match deadline {
                    Some(d) => sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                break;
            }
            _ = &mut ctrl_c => {
                break;
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }

    stats.print_line(t0.elapsed());
    let _ = shutdown_tx.send(true);

    let drain = tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    });
    let _ = drain.await;
    Ok(())
}

fn spawn_bot(
    tasks: &mut JoinSet<()>,
    idx: usize,
    cfg: &Arc<SharedConfig>,
    stats: &Arc<Stats>,
    shutdown_rx: &watch::Receiver<bool>,
) {
    let cfg = Arc::clone(cfg);
    let stats = Arc::clone(stats);
    let shutdown_rx = shutdown_rx.clone();
    tasks.spawn(async move {
        let name = format!("Bot{idx:04}");
        if run_bot(&name, &cfg, &stats, shutdown_rx).await.is_err() {
            stats.failed.fetch_add(1, Ordering::Relaxed);
        }
    });
}

async fn run_bot(
    name: &str,
    cfg: &SharedConfig,
    stats: &Stats,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    if *shutdown_rx.borrow() {
        return Ok(());
    }

    let t_join = Instant::now();
    let stream = tokio::select! {
        biased;
        _ = shutdown_rx.changed() => return Ok(()),
        res = TcpStream::connect(&cfg.addr) => res.context("connect")?,
    };

    let mut guard = BotGuard {
        stats,
        connected: true,
        joined: false,
    };
    stats.connected.fetch_add(1, Ordering::Relaxed);

    let mut conn = Conn::new(stream);
    handshake_and_login(&mut conn, &cfg.host, cfg.port, name, &mut shutdown_rx).await?;
    if *shutdown_rx.borrow() {
        return Ok(());
    }
    send_client_settings(&mut conn).await?;

    // Empty reply packets have zero-capacity Vecs and perform no heap allocations.
    let empty_coc_ack = Packet::new(id::CFG_SB_ACCEPT_COC, Vec::new());
    let empty_finish_ack = Packet::new(id::CFG_SB_FINISH_ACK, Vec::new());
    let empty_config_ack = Packet::new(id::PLAY_SB_CONFIG_ACK, Vec::new());
    let mut tp_reply = Packet::new(id::PLAY_SB_TELEPORT_CONFIRM, Vec::with_capacity(5));

    let mut play = false;
    let mut joined_once = false;
    let mut switch_pending = false;
    let mut reconfiguring = false;
    let mut saw_swap = false;
    // Start switching to server_b (index 1), assuming initial `try` lands on server_a.
    let mut switch_idx = 1usize;
    let mut next_switch = tokio::time::Instant::now() + cfg.switch_every;
    let switch_enabled = cfg.switch_pkts.is_some();

    loop {
        tokio::select! {
            res = conn.reader.read() => {
                let Some(p) = res? else {
                    bail!("connection closed");
                };
                if !play {
                    match p.id {
                        id::CFG_DISCONNECT => bail!("disconnected in config"),
                        id::CFG_COOKIE_REQUEST => {
                            let key = p.reader().string(32767)?;
                            let mut w = Writer::new();
                            w.string(&key).bool(false);
                            conn.writer.write(&w.packet(id::CFG_SB_COOKIE_RESPONSE)).await?;
                        }
                        id::CFG_KEEPALIVE => {
                            conn.writer.write(&Packet::new(id::CFG_SB_KEEPALIVE, p.data)).await?;
                        }
                        id::CFG_PING => {
                            conn.writer.write(&Packet::new(id::CFG_SB_PONG, p.data)).await?;
                        }
                        id::CFG_KNOWN_PACKS => {
                            conn.writer.write(&Packet::new(id::CFG_SB_KNOWN_PACKS, p.data)).await?;
                        }
                        id::CFG_CODE_OF_CONDUCT => {
                            conn.writer.write(&empty_coc_ack).await?;
                        }
                        id::CFG_FINISH => {
                            conn.writer.write(&empty_finish_ack).await?;
                            play = true;
                        }
                        _ => {}
                    }
                } else {
                    match p.id {
                        id::PLAY_LOGIN => {
                            if !joined_once {
                                joined_once = true;
                                guard.joined = true;
                                stats.joined.fetch_add(1, Ordering::Relaxed);
                                stats.join_ns_sum.fetch_add(
                                    t_join.elapsed().as_nanos() as u64,
                                    Ordering::Relaxed,
                                );
                                stats.join_count.fetch_add(1, Ordering::Relaxed);
                                if switch_enabled {
                                    next_switch = tokio::time::Instant::now() + cfg.switch_every;
                                }
                            } else if switch_pending {
                                switch_pending = false;
                                reconfiguring = false;
                                saw_swap = false;
                                stats.switches.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        id::PLAY_RESPAWN => {
                            if switch_pending && !reconfiguring {
                                switch_pending = false;
                                saw_swap = false;
                                stats.switches.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        id::PLAY_GAME_EVENT | id::PLAY_SIMULATION_DISTANCE => {
                            if switch_pending && !reconfiguring {
                                saw_swap = true;
                            }
                        }
                        id::PLAY_COMMANDS => {
                            if switch_pending && !reconfiguring && saw_swap {
                                switch_pending = false;
                                saw_swap = false;
                                stats.switches.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        id::PLAY_POSITION => {
                            let tp = p.reader().varint()?;
                            tp_reply.data.clear();
                            write_varint(&mut tp_reply.data, tp);
                            conn.writer.write(&tp_reply).await?;
                            if switch_pending && !reconfiguring && saw_swap {
                                switch_pending = false;
                                saw_swap = false;
                                stats.switches.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        id::PLAY_KEEPALIVE => {
                            conn.writer.write(&Packet::new(id::PLAY_SB_KEEPALIVE, p.data)).await?;
                        }
                        id::PLAY_START_CONFIG => {
                            conn.writer.write(&empty_config_ack).await?;
                            play = false;
                            if switch_pending {
                                reconfiguring = true;
                            }
                        }
                        id::PLAY_DISCONNECT => bail!("disconnected in play"),
                        _ => {}
                    }
                }
            }
            _ = sleep_until(next_switch), if switch_enabled && play && joined_once => {
                if let Some(pkts) = &cfg.switch_pkts {
                    let pkt = &pkts[switch_idx];
                    switch_idx ^= 1;
                    switch_pending = true;
                    saw_swap = false;
                    conn.writer.write(pkt).await?;
                    next_switch = tokio::time::Instant::now() + cfg.switch_every;
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

async fn handshake_and_login(
    conn: &mut Conn,
    host: &str,
    port: u16,
    name: &str,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let mut w = Writer::new();
    w.varint(PROTO).string(host).u16(port).varint(2);
    conn.send(&w.packet(0x00)).await?;

    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    conn.send(&w.packet(id::LOGIN_SB_START)).await?;

    loop {
        let p = tokio::select! {
            biased;
            _ = shutdown_rx.changed() => return Ok(()),
            res = conn.read() => res?,
        };
        match p.id {
            id::LOGIN_DISCONNECT => bail!("login disconnect"),
            id::LOGIN_ENCRYPTION_REQUEST => bail!("proxy requires online_mode = false"),
            id::LOGIN_SET_COMPRESSION => conn.set_compression(p.reader().varint()?),
            id::LOGIN_PLUGIN_REQUEST => {
                let msg_id = p.reader().varint()?;
                let mut w = Writer::new();
                w.varint(msg_id).bool(false);
                conn.send(&w.packet(id::LOGIN_SB_PLUGIN_RESPONSE)).await?;
            }
            id::LOGIN_SUCCESS => break,
            _ => {}
        }
    }
    conn.send(&Packet::new(id::LOGIN_SB_ACK, Vec::new()))
        .await?;
    Ok(())
}

async fn send_client_settings(conn: &mut Conn) -> Result<()> {
    let mut w = Writer::new();
    w.string("en_us")
        .bytes(&[2])
        .varint(0)
        .bytes(&[1, 0x7f])
        .varint(1)
        .bytes(&[0, 1])
        .varint(0);
    conn.send(&w.packet(id::CFG_SB_CLIENT_INFO)).await?;

    let mut w = Writer::new();
    w.string("minecraft:brand").string("sweepbot");
    conn.send(&w.packet(id::CFG_SB_PLUGIN)).await?;
    Ok(())
}
