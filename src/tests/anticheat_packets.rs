use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::{self, AntiCheatConfig};
use crate::codec::Conn;
use crate::protocol::{Packet, Writer};
use crate::versions;

async fn recording_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = recording_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn recording_backend_conn(
    s: TcpStream,
    tx: mpsc::UnboundedSender<Packet>,
) -> anyhow::Result<()> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let mut c = Conn::new(s);
    let _hs = c.read().await?;
    let _start = c.read().await?;

    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let resp = c.read().await?;
    let mut r = resp.reader();
    let _ = r.varint()?;
    let _ = r.bytes(1)?;
    let (sig, payload) = r.remaining().split_at(32);
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(payload);
    mac.verify_slice(sig).unwrap();

    c.send(&Packet::new(0x02, vec![])).await?;
    assert_eq!(c.read().await?.id, 0x03);

    // Config phase
    let mut w = Writer::new();
    w.string("sweep:server").bytes(b"lobby");
    c.send(&w.packet(0x01)).await?;
    c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
        .await?;
    loop {
        let p = c.read().await?;
        if p.id == 0x00 {
            break;
        }
    }
    c.send(&Packet::new(0x03, vec![])).await?;
    loop {
        if c.read().await?.id == 0x03 {
            break;
        }
    }

    // Play phase: Welcome + Commands + Login (entity_id = 42, survival).
    let ids = versions::ids(PROTO).unwrap();
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push("welcome to lobby", "white")
            .encode(PROTO),
    )
    .bytes(&[0]);
    c.send(&w.packet(ids.play_cb_system_chat)).await?;

    let mut w = Writer::new();
    w.varint(2)
        .bytes(&[0x00])
        .varint(1)
        .varint(1)
        .bytes(&[0x05])
        .varint(0)
        .string("spawn")
        .varint(0);
    c.send(&w.packet(ids.play_cb_commands)).await?;

    let mut w = Writer::new();
    w.bytes(&42i32.to_be_bytes())
        .bool(false)
        .varint(1)
        .string("minecraft:overworld")
        .varint(20)
        .varint(10)
        .varint(10)
        .bool(false)
        .bool(true)
        .bool(false)
        .varint(0)
        .string("minecraft:overworld")
        .bytes(&0i64.to_be_bytes())
        .bytes(&[0u8]);
    c.send(&w.packet(ids.play_cb_login)).await?;

    loop {
        let p = c.read().await?;
        let _ = tx.send(p.clone());
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            let mut w = Writer::new();
            w.string(&format!("echo:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_packet_checks_drop_bad_slot_and_action_but_forward_inventory() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = recording_backend(pkt_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        ..Default::default()
    };
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: ac_cfg,
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO).unwrap();
    let slot_pkt_id = ids.play_sb_held_item_slot.unwrap();
    let (mut player, _) = join_as(addr, "PacketCheater", "localhost", None).await;

    // Wait for play_cb_login to pass through proxy so entity_id = 42 is observed.
    let _ = read_until(&mut player, ids.play_cb_login).await;

    // 1. Valid slot (3) -> forwarded to backend.
    let mut w = Writer::new();
    w.bytes(&3i16.to_be_bytes());
    player.send(&w.packet(slot_pkt_id)).await.unwrap();

    // 2. Invalid slot (9) -> flagged as badpackets_slot and DROPPED.
    let mut w = Writer::new();
    w.bytes(&9i16.to_be_bytes());
    player.send(&w.packet(slot_pkt_id)).await.unwrap();

    // 3. Invalid entity_action (entity_id = 999 != 42) -> flagged and DROPPED.
    let mut w = Writer::new();
    w.varint(999).varint(3).varint(0);
    player
        .send(&w.packet(ids.play_sb_entity_action))
        .await
        .unwrap();

    // 4. Self-interact (entity_id = 42) -> flagged as invalid_interact and DROPPED.
    let mut w = Writer::new();
    w.varint(42).varint(0).varint(0).bool(false);
    player.send(&w.packet(ids.play_sb_interact)).await.unwrap();

    // 5. Out-of-bounds container click (window 0, slot 50 >= 46) -> flagged as inventory, NOT dropped.
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, PROTO, 0);
    w.varint(1)
        .bytes(&50i16.to_be_bytes())
        .bytes(&[0u8])
        .varint(0)
        .varint(0)
        .varint(0);
    player
        .send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();

    // Synchronization barrier via chat echo.
    let mut w = Writer::new();
    w.string("sync-packets");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:sync-packets"));

    let mut saw_valid_slot = false;
    let mut saw_container_click = false;
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == slot_pkt_id {
            let slot = anticheat::packets::parse_sb_held_item_slot(&p.data).unwrap();
            assert_ne!(slot, 9, "bad held_item_slot=9 must be dropped");
            if slot == 3 {
                saw_valid_slot = true;
            }
        }
        assert_ne!(
            p.id, ids.play_sb_entity_action,
            "bad entity_action must be dropped"
        );
        assert_ne!(p.id, ids.play_sb_interact, "self-interact must be dropped");
        if p.id == ids.play_sb_container_click {
            saw_container_click = true;
        }
    }
    assert!(saw_valid_slot, "valid slot 3 should have reached backend");
    assert!(
        saw_container_click,
        "container_click must never be dropped even when flagged"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="badpackets_slot"} 1"#),
        "expected badpackets_slot metric: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="badpackets_action"} 1"#),
        "expected badpackets_action metric: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="invalid_interact"} 1"#),
        "expected invalid_interact metric: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="inventory"} 1"#),
        "expected inventory metric: {rendered}"
    );
}
