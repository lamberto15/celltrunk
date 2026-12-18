//! Live end-to-end SIP trunk integration test against a real `baresip` process
//! and a local UDP fake SIP server on macOS / Linux.

use baresip_ctrl::{
    detect_baresip_bin, write_baresip_dir, AudioMode, BaresipClient, BaresipClientConfig,
    BaresipProcess, BaresipProcessConfig, BaresipRenderConfig,
};
use cellular_mock::MockCellularBackend;
use gateway_core::{CallDirection, GatewayEngine};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// Find a non-loopback IPv4 interface address on the host (needed because `libre` on macOS
/// ignores `IFF_LOOPBACK` interfaces when building local address lists).
fn detect_non_loopback_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

fn free_udp_port(ip: Ipv4Addr) -> u16 {
    let s = UdpSocket::bind(SocketAddr::new(IpAddr::V4(ip), 0)).unwrap();
    s.local_addr().unwrap().port()
}

fn free_tcp_port(ip: Ipv4Addr) -> u16 {
    let l = TcpListener::bind(SocketAddr::new(IpAddr::V4(ip), 0)).unwrap();
    l.local_addr().unwrap().port()
}

fn parse_header<'a>(msg: &'a str, name: &str) -> Option<&'a str> {
    let target = name.to_ascii_lowercase();
    for line in msg.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().to_ascii_lowercase() == target {
                return Some(v.trim());
            }
        }
    }
    None
}

fn parse_via_headers(msg: &str) -> Vec<String> {
    let mut vias = Vec::new();
    for line in msg.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("via") {
                vias.push(v.trim().to_string());
            }
        }
    }
    vias
}

fn parse_sip_params(hdr: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let rest = hdr.trim().strip_prefix("Digest").unwrap_or(hdr).trim();
    for part in rest.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            let val = v.trim().trim_matches('"').to_string();
            map.insert(k.trim().to_ascii_lowercase(), val);
        }
    }
    map
}

/// Minimal RFC 1321 MD5 for verifying `baresip` SIP digest auth in this test.
fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = input.to_vec();
    let orig_bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&orig_bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

struct FakePacket {
    src: SocketAddr,
    text: String,
}

#[tokio::test]
async fn live_baresip_register_outbound_busy_and_inbound() {
    if detect_baresip_bin().is_none() {
        eprintln!("SKIPPING live_baresip test: baresip binary not installed");
        return;
    }
    let Some(lan_ip) = detect_non_loopback_ipv4() else {
        eprintln!("SKIPPING live_baresip test: no non-loopback IPv4 interface available");
        return;
    };

    let server_sock = Arc::new(
        tokio::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(lan_ip), 0))
            .await
            .unwrap(),
    );
    let server_addr = server_sock.local_addr().unwrap();

    let sip_port = free_udp_port(lan_ip);
    let tcp_port = free_tcp_port(Ipv4Addr::LOCALHOST);

    let runtime_dir = std::env::temp_dir().join(format!("celltrunk-test-{}", uuid::Uuid::new_v4()));
    let username = "g00000000000000000000000000000001";
    let password = "super-secret-trunk-password";
    let realm = "example.invalid";
    let nonce = "testnonce123456";

    let render_cfg = BaresipRenderConfig {
        registrar_host: lan_ip.to_string(),
        registrar_port: server_addr.port(),
        register_username: username.to_string(),
        register_password: password.to_string(),
        register_expires: 180,
        local_bind_ip: lan_ip.to_string(),
        local_sip_port: sip_port,
        net_interface: None,
        ctrl_tcp_host: "127.0.0.1".to_string(),
        ctrl_tcp_port: tcp_port,
        module_path: None,
        audio_mode: AudioMode::Mock,
        audio_source: None,
        audio_player: None,
    };
    write_baresip_dir(&render_cfg, &runtime_dir).unwrap();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let baresip_proc = BaresipProcess::spawn(
        BaresipProcessConfig {
            bin_path: None,
            runtime_dir: runtime_dir.clone(),
            restart_delay: Duration::from_secs(1),
        },
        shutdown_rx.clone(),
    )
    .unwrap();

    let sip = Arc::new(BaresipClient::start(BaresipClientConfig {
        ctrl_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), tcp_port),
        registrar_host: lan_ip.to_string(),
        registrar_port: server_addr.port(),
        register_username: username.to_string(),
        inbound_did: "inbound".to_string(),
        reconnect_initial: Duration::from_millis(100),
        reconnect_max: Duration::from_millis(500),
        command_timeout: Duration::from_secs(5),
    }));

    let mock = Arc::new(MockCellularBackend::new());
    let (engine, mut status_rx) =
        GatewayEngine::new(sip.clone(), mock.clone(), Duration::from_secs(3));
    let engine_handle = tokio::spawn(engine.run(shutdown_rx.clone()));

    let (pkt_tx, mut pkt_rx) = mpsc::channel::<FakePacket>(64);
    let server_recv = Arc::clone(&server_sock);
    let mut server_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            tokio::select! {
                _ = server_shutdown.changed() => {
                    if *server_shutdown.borrow() { break; }
                }
                res = server_recv.recv_from(&mut buf) => {
                    if let Ok((n, src)) = res {
                        let text = String::from_utf8_lossy(&buf[..n]).to_string();
                        let _ = pkt_tx.send(FakePacket { src, text }).await;
                    }
                }
            }
        }
    });

    // Helper: wait for a packet matching predicate, replying 401 to unauthenticated REGISTERs automatically.
    let mut registered_src: Option<SocketAddr> = None;

    // 1. Handle REGISTER challenge + authenticated 200 OK
    let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < reg_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(5), pkt_rx.recv())
            .await
            .expect("timed out waiting for REGISTER")
            .unwrap();
        if pkt.text.starts_with("REGISTER ") {
            let expires: u16 = parse_header(&pkt.text, "Expires")
                .and_then(|v| v.parse().ok())
                .unwrap_or(180);
            assert!(expires <= 300, "Expires must be <= 300, got {expires}");

            let via = parse_via_headers(&pkt.text).join("\r\nVia: ");
            let from = parse_header(&pkt.text, "From").unwrap();
            let to = parse_header(&pkt.text, "To").unwrap();
            let call_id = parse_header(&pkt.text, "Call-ID").unwrap();
            let cseq = parse_header(&pkt.text, "CSeq").unwrap();

            if let Some(auth) = parse_header(&pkt.text, "Authorization") {
                let params = parse_sip_params(auth);
                let u = params.get("username").unwrap();
                let r = params.get("realm").unwrap();
                let uri = params.get("uri").unwrap();
                let resp_hex = params.get("response").unwrap();
                let ha1 = md5_hex(format!("{u}:{r}:{password}").as_bytes());
                let ha2 = md5_hex(format!("REGISTER:{uri}").as_bytes());
                let expected = md5_hex(format!("{ha1}:{nonce}:{ha2}").as_bytes());
                assert_eq!(resp_hex, &expected, "SIP digest auth response mismatch");

                let contact = parse_header(&pkt.text, "Contact").unwrap();
                let ok_pkt = format!(
                    "SIP/2.0 200 OK\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to};tag=srv-reg\r\nCall-ID: {call_id}\r\nCSeq: {cseq}\r\nContact: {contact};expires={expires}\r\nExpires: {expires}\r\nContent-Length: 0\r\n\r\n"
                );
                server_sock
                    .send_to(ok_pkt.as_bytes(), pkt.src)
                    .await
                    .unwrap();
                registered_src = Some(pkt.src);
                break;
            } else {
                let chal = format!(
                    "SIP/2.0 401 Unauthorized\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to};tag=srv-chal\r\nCall-ID: {call_id}\r\nCSeq: {cseq}\r\nWWW-Authenticate: Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=MD5\r\nContent-Length: 0\r\n\r\n"
                );
                server_sock.send_to(chal.as_bytes(), pkt.src).await.unwrap();
            }
        }
    }
    let reg_src = registered_src.expect("baresip did not complete REGISTER");
    assert_eq!(reg_src, SocketAddr::new(IpAddr::V4(lan_ip), sip_port));

    tokio::time::timeout(
        Duration::from_secs(5),
        status_rx.wait_for(|s| s.sip_registered),
    )
    .await
    .expect("gateway did not observe SipEvent::Registered")
    .unwrap();

    // 2. Outbound call: fake SIP server sends INVITE -> mock answers -> baresip sends 200 OK (PCMA/PCMU)
    let sdp = format!(
        "v=0\r\no=- 10 10 IN IP4 {lan_ip}\r\ns=-\r\nc=IN IP4 {lan_ip}\r\nt=0 0\r\nm=audio 42000 RTP/AVP 8 0 101\r\na=rtpmap:101 telephone-event/8000\r\n"
    );
    let out_call_id = "srv-out-call-1@test";
    let invite_out = format!(
        "INVITE sip:+15550001111@{lan_ip}:{sip_port} SIP/2.0\r\n\
         Via: SIP/2.0/UDP {server_addr};branch=z9hG4bK-out1\r\n\
         Record-Route: <sip:{server_addr};lr>\r\n\
         Max-Forwards: 70\r\n\
         From: <sip:proxy@{server_addr}>;tag=srv-out-from\r\n\
         To: <sip:+15550001111@{lan_ip}:{sip_port}>\r\n\
         Call-ID: {out_call_id}\r\n\
         CSeq: 1 INVITE\r\n\
         Contact: <sip:fs@{server_addr}>\r\n\
         Content-Type: application/sdp\r\n\
         Content-Length: {}\r\n\r\n{sdp}",
        sdp.len()
    );
    server_sock
        .send_to(invite_out.as_bytes(), reg_src)
        .await
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(5),
        status_rx.wait_for(|s| s.state == "outbound_dialing"),
    )
    .await
    .expect("expected outbound_dialing")
    .unwrap();
    assert_eq!(
        mock.snapshot().current_call.unwrap().remote_number,
        "+15550001111"
    );

    // 2b. Verify baresip sends 183 Session Progress with bidirectional (sendrecv) SDP
    // so early media ringback/announcements reach the caller before 200 OK.
    let mut saw_183_sendrecv = false;
    let early_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < early_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if parse_header(&pkt.text, "Call-ID") == Some(out_call_id)
            && pkt.text.starts_with("SIP/2.0 183")
        {
            assert!(
                pkt.text.contains("a=sendrecv"),
                "expected 183 SDP to advertise a=sendrecv, got:\n{}",
                pkt.text
            );
            assert!(
                !pkt.text.contains("a=recvonly"),
                "expected 183 SDP not to advertise a=recvonly, got:\n{}",
                pkt.text
            );
            saw_183_sendrecv = true;
            break;
        }
    }
    assert!(
        saw_183_sendrecv,
        "expected SIP 183 Session Progress with a=sendrecv on outbound INVITE"
    );

    // 3. While OutboundDialing, send a 2nd concurrent INVITE -> must get 486 Busy Here!
    let busy_call_id = "srv-out-call-busy@test";
    let invite_busy = format!(
        "INVITE sip:+15559999999@{lan_ip}:{sip_port} SIP/2.0\r\n\
         Via: SIP/2.0/UDP {server_addr};branch=z9hG4bK-busy1\r\n\
         Max-Forwards: 70\r\n\
         From: <sip:proxy@{server_addr}>;tag=srv-busy-from\r\n\
         To: <sip:+15559999999@{lan_ip}:{sip_port}>\r\n\
         Call-ID: {busy_call_id}\r\n\
         CSeq: 1 INVITE\r\n\
         Contact: <sip:fs@{server_addr}>\r\n\
         Content-Type: application/sdp\r\n\
         Content-Length: {}\r\n\r\n{sdp}",
        sdp.len()
    );
    server_sock
        .send_to(invite_busy.as_bytes(), reg_src)
        .await
        .unwrap();

    let mut saw_486 = false;
    let busy_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < busy_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if parse_header(&pkt.text, "Call-ID") == Some(busy_call_id)
            && pkt.text.starts_with("SIP/2.0 486")
        {
            saw_486 = true;
            // Send ACK for 486
            let to = parse_header(&pkt.text, "To").unwrap();
            let ack = format!(
                "ACK sip:+15559999999@{lan_ip}:{sip_port} SIP/2.0\r\nVia: SIP/2.0/UDP {server_addr};branch=z9hG4bK-busy1\r\nMax-Forwards: 70\r\nFrom: <sip:proxy@{server_addr}>;tag=srv-busy-from\r\nTo: {to}\r\nCall-ID: {busy_call_id}\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n"
            );
            server_sock.send_to(ack.as_bytes(), reg_src).await.unwrap();
            break;
        }
    }
    assert!(
        saw_486,
        "expected SIP 486 Busy Here for concurrent outbound INVITE"
    );

    // Answer 1st call on mock cellular -> baresip replies 200 OK with PCMA/PCMU SDP
    mock.trigger_answer().unwrap();
    let mut out_to_hdr = String::new();
    let ans_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < ans_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if parse_header(&pkt.text, "Call-ID") == Some(out_call_id)
            && pkt.text.starts_with("SIP/2.0 200")
        {
            assert!(pkt.text.contains("PCMA") || pkt.text.contains("PCMU"));
            out_to_hdr = parse_header(&pkt.text, "To").unwrap().to_string();
            let ack = format!(
                "ACK sip:{username}@{lan_ip}:{sip_port} SIP/2.0\r\nVia: SIP/2.0/UDP {server_addr};branch=z9hG4bK-ack1\r\nMax-Forwards: 70\r\nFrom: <sip:proxy@{server_addr}>;tag=srv-out-from\r\nTo: {out_to_hdr}\r\nCall-ID: {out_call_id}\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n"
            );
            server_sock.send_to(ack.as_bytes(), reg_src).await.unwrap();
            break;
        }
    }
    assert!(
        !out_to_hdr.is_empty(),
        "expected 200 OK for answered outbound call"
    );
    tokio::time::timeout(
        Duration::from_secs(3),
        status_rx.wait_for(|s| s.state == "active"),
    )
    .await
    .unwrap()
    .unwrap();

    // 4. Cellular hangup -> baresip sends BYE -> fake SIP server replies 200 OK -> Idle
    mock.trigger_hangup(gateway_core::DisconnectCause::NormalClearing)
        .unwrap();
    let mut saw_bye = false;
    let bye_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < bye_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if parse_header(&pkt.text, "Call-ID") == Some(out_call_id) && pkt.text.starts_with("BYE ") {
            assert!(pkt.text.contains(&format!("Route: <sip:{server_addr};lr>")));
            let via = parse_via_headers(&pkt.text).join("\r\nVia: ");
            let from = parse_header(&pkt.text, "From").unwrap();
            let to = parse_header(&pkt.text, "To").unwrap();
            let cseq = parse_header(&pkt.text, "CSeq").unwrap();
            let ok = format!(
                "SIP/2.0 200 OK\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to}\r\nCall-ID: {out_call_id}\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n"
            );
            server_sock.send_to(ok.as_bytes(), pkt.src).await.unwrap();
            saw_bye = true;
            break;
        }
    }
    assert!(saw_bye, "expected BYE from baresip after cellular hangup");
    tokio::time::timeout(
        Duration::from_secs(3),
        status_rx.wait_for(|s| s.state == "idle"),
    )
    .await
    .unwrap()
    .unwrap();

    // 5. Inbound GSM call -> INVITE from SAME registered UDP socket with caller_id in From
    mock.trigger_inbound("+14155551234".into()).unwrap();
    let mut in_invite_pkt: Option<FakePacket> = None;
    let in_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < in_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if pkt.text.starts_with("INVITE sip:inbound@") {
            in_invite_pkt = Some(pkt);
            break;
        }
    }
    let inv = in_invite_pkt.expect("expected inbound INVITE to the SIP server");
    assert_eq!(
        inv.src, reg_src,
        "inbound INVITE must originate from registered UDP socket"
    );
    let inv_from = parse_header(&inv.text, "From").unwrap();
    assert!(
        inv_from.contains("+14155551234"),
        "From header must contain cellular caller ID: {inv_from}"
    );

    let via = parse_via_headers(&inv.text).join("\r\nVia: ");
    let to = parse_header(&inv.text, "To").unwrap();
    let in_call_id = parse_header(&inv.text, "Call-ID").unwrap();
    let cseq = parse_header(&inv.text, "CSeq").unwrap();
    let ok_in = format!(
        "SIP/2.0 200 OK\r\nVia: {via}\r\nFrom: {inv_from}\r\nTo: {to};tag=srv-in-to\r\nCall-ID: {in_call_id}\r\nCSeq: {cseq}\r\nContact: <sip:fs@{server_addr}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
        sdp.len()
    );
    server_sock
        .send_to(ok_in.as_bytes(), inv.src)
        .await
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(4),
        status_rx.wait_for(|s| s.state == "active" && s.direction == Some(CallDirection::Inbound)),
    )
    .await
    .expect("expected inbound call to become active")
    .unwrap();

    // Fake SIP server sends BYE to close inbound call
    let bye_in = format!(
        "BYE sip:+14155551234@{lan_ip}:{sip_port} SIP/2.0\r\nVia: SIP/2.0/UDP {server_addr};branch=z9hG4bK-inbye\r\nMax-Forwards: 70\r\nFrom: {to};tag=srv-in-to\r\nTo: {inv_from}\r\nCall-ID: {in_call_id}\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n"
    );
    server_sock
        .send_to(bye_in.as_bytes(), reg_src)
        .await
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(4),
        status_rx.wait_for(|s| s.state == "idle"),
    )
    .await
    .expect("expected gateway to return to idle after inbound BYE")
    .unwrap();

    // 6. Outbound INVITE rejected by cellular UserBusy after 183 early media -> 486 Busy Here
    let reject_call_id = "srv-out-reject-busy@test";
    let invite_reject = format!(
        "INVITE sip:+15557778888@{lan_ip}:{sip_port} SIP/2.0\r\n\
         Via: SIP/2.0/UDP {server_addr};branch=z9hG4bK-rej1\r\n\
         Record-Route: <sip:{server_addr};lr>\r\n\
         Max-Forwards: 70\r\n\
         From: <sip:proxy@{server_addr}>;tag=srv-rej-from\r\n\
         To: <sip:+15557778888@{lan_ip}:{sip_port}>\r\n\
         Call-ID: {reject_call_id}\r\n\
         CSeq: 1 INVITE\r\n\
         Contact: <sip:fs@{server_addr}>\r\n\
         Content-Type: application/sdp\r\n\
         Content-Length: {}\r\n\r\n{sdp}",
        sdp.len()
    );
    server_sock
        .send_to(invite_reject.as_bytes(), reg_src)
        .await
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(5),
        status_rx.wait_for(|s| s.state == "outbound_dialing"),
    )
    .await
    .expect("expected outbound_dialing for reject test")
    .unwrap();

    mock.trigger_reject(gateway_core::DisconnectCause::UserBusy)
        .unwrap();
    let mut saw_reject_486 = false;
    let reject_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < reject_deadline {
        let pkt = tokio::time::timeout(Duration::from_secs(2), pkt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if parse_header(&pkt.text, "Call-ID") == Some(reject_call_id)
            && pkt.text.starts_with("SIP/2.0 486")
        {
            assert!(pkt.text.contains("Busy Here"));
            let to = parse_header(&pkt.text, "To").unwrap();
            let ack = format!(
                "ACK sip:+15557778888@{lan_ip}:{sip_port} SIP/2.0\r\nVia: SIP/2.0/UDP {server_addr};branch=z9hG4bK-rej1\r\nMax-Forwards: 70\r\nFrom: <sip:proxy@{server_addr}>;tag=srv-rej-from\r\nTo: {to}\r\nCall-ID: {reject_call_id}\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n"
            );
            server_sock.send_to(ack.as_bytes(), reg_src).await.unwrap();
            saw_reject_486 = true;
            break;
        }
    }
    assert!(
        saw_reject_486,
        "expected SIP 486 Busy Here after cellular UserBusy reject"
    );

    tokio::time::timeout(
        Duration::from_secs(4),
        status_rx.wait_for(|s| s.state == "idle"),
    )
    .await
    .expect("expected gateway to return to idle after 486 reject")
    .unwrap();

    let _ = shutdown_tx.send(true);
    sip.stop().await;
    let _ = engine_handle.await;
    baresip_proc.wait().await;
    let _ = std::fs::remove_dir_all(&runtime_dir);
}
