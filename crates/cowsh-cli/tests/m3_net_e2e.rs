use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn find_guest_artifacts() -> Option<(PathBuf, PathBuf)> {
    let root = repo_root();
    let k = root.join("build/Image");
    let i = root.join("build/initramfs.cpio.gz");
    if k.is_file() && i.is_file() {
        Some((k, i))
    } else {
        None
    }
}

fn signed_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let ent = repo_root().join("entitlements.plist");
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(&ent)
        .arg(&bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    bin
}

fn free_loopback_port() -> u16 {
    let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn virtio_net_offline_isolation_outbound_and_publish_end_to_end() {
    let require = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if require {
            panic!("COWSH_REQUIRE_E2E set without build/Image and build/initramfs.cpio.gz");
        }
        return;
    };

    let bin = signed_bin();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("cowsh-m3-net-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&home).unwrap();

    let run = |args: &[&str]| {
        Command::new(&bin)
            .env("COWSH_HOME", &home)
            .env("COWSH_KERNEL", &kernel)
            .env("COWSH_INITRD", &initrd)
            .env("COWSH_NO_POOL", "1")
            .args(args)
            .output()
            .expect("spawn cowsh")
    };

    // Freeze a clean snapshot for fast CoW thaw network tests.
    let freeze = run(&["freeze", "netbase"]);
    assert!(
        freeze.status.success(),
        "freeze netbase failed: stderr={}",
        String::from_utf8_lossy(&freeze.stderr)
    );

    // 1. Offline isolation by default (no `--net`).
    let offline = run(&[
        "-s",
        "netbase",
        "-T",
        "15",
        "-c",
        "cat /etc/resolv.conf 2>/dev/null || echo no-resolv; busybox ip -o -4 addr show dev eth0 || true",
    ]);
    assert!(
        offline.status.success(),
        "offline check failed: stderr={}",
        String::from_utf8_lossy(&offline.stderr)
    );
    let offline_out = String::from_utf8_lossy(&offline.stdout);
    assert!(
        !offline_out.contains("10.0.2.15"),
        "expected eth0 offline without --net, got: {offline_out}"
    );

    // 2. Outbound TCP + HTTP (`--net`) over both cold boot and instant CoW thaw.
    let tcp_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let host_http_port = tcp_listener.local_addr().unwrap().port();
    let srv_handle = thread::spawn(move || {
        for _ in 0..2 {
            let (mut conn, _) = tcp_listener.accept().unwrap();
            let mut req_buf = [0u8; 512];
            let _ = conn.read(&mut req_buf);
            let body = "hello-from-host-nat\n";
            let resp = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            conn.write_all(resp.as_bytes()).unwrap();
        }
    });

    let cold_http_cmd = format!(
        "busybox ip -o -4 addr show dev eth0 && busybox wget -qO- http://10.0.2.2:{host_http_port}/"
    );
    let cold_http = run(&["--cold", "--net", "-T", "20", "-c", &cold_http_cmd]);
    assert!(
        cold_http.status.success(),
        "cold --net http failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cold_http.stdout),
        String::from_utf8_lossy(&cold_http.stderr)
    );
    let cold_out = String::from_utf8_lossy(&cold_http.stdout);
    assert!(cold_out.contains("10.0.2.15/24"), "stdout={cold_out}");
    assert!(
        cold_out.contains("hello-from-host-nat"),
        "stdout={cold_out}"
    );

    let thaw_http_cmd = format!("busybox wget -qO- http://10.0.2.2:{host_http_port}/");
    let thaw_http = run(&["-s", "netbase", "--net", "-T", "15", "-c", &thaw_http_cmd]);
    assert!(
        thaw_http.status.success(),
        "thaw --net http failed: stdout={} stderr={}",
        String::from_utf8_lossy(&thaw_http.stdout),
        String::from_utf8_lossy(&thaw_http.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&thaw_http.stdout).trim(),
        "hello-from-host-nat"
    );
    srv_handle.join().unwrap();

    // 3. ICMP ping & bidirectional UDP (`--net`).
    let ping = run(&[
        "-s",
        "netbase",
        "--net",
        "-T",
        "15",
        "-c",
        "busybox ping -c 2 -W 1 10.0.2.2",
    ]);
    assert!(
        ping.status.success(),
        "thaw --net ping failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ping.stdout),
        String::from_utf8_lossy(&ping.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ping.stdout).contains("2 packets received"),
        "stdout={}",
        String::from_utf8_lossy(&ping.stdout)
    );

    let udp_srv = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let host_udp_port = udp_srv.local_addr().unwrap().port();
    udp_srv
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let udp_handle = thread::spawn(move || {
        let mut buf = [0u8; 516];
        // TFTP WRQ packet from guest -> ACK block 0 (re-ACK if guest retransmits WRQ).
        let (n2, peer2) = loop {
            let (n, peer) = udp_srv.recv_from(&mut buf).unwrap();
            if n >= 4 && buf[0] == 0 && buf[1] == 2 {
                udp_srv.send_to(&[0, 4, 0, 0], peer).unwrap();
                continue;
            }
            assert!(
                n > 4 && buf[0] == 0 && buf[1] == 3,
                "unexpected TFTP packet (expected WRQ or DATA): {:?}",
                &buf[..n]
            );
            break (n, peer);
        };
        // TFTP DATA block 1 containing `/etc/hosts` -> ACK block 1.
        udp_srv.send_to(&[0, 4, 0, 1], peer2).unwrap();
        String::from_utf8_lossy(&buf[4..n2]).into_owned()
    });
    let udp_cmd = format!("busybox tftp -p -l /etc/hosts -r payload.txt 10.0.2.2 {host_udp_port}");
    let udp_run = run(&["-s", "netbase", "--net", "-T", "15", "-c", &udp_cmd]);
    assert!(
        udp_run.status.success(),
        "thaw --net udp tftp failed: stdout={} stderr={}",
        String::from_utf8_lossy(&udp_run.stdout),
        String::from_utf8_lossy(&udp_run.stderr)
    );
    let transferred = udp_handle.join().unwrap();
    assert!(
        transferred.contains("localhost cowsh"),
        "expected /etc/hosts content over UDP, got: {transferred:?}"
    );

    // 4. Inbound host -> guest port publish (`-p HOST_PORT:18080`).
    let host_pub_port = free_loopback_port();
    let pub_arg = format!("{host_pub_port}:18080");
    let client_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", host_pub_port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = stream.write_all(b"GET / HTTP/1.0\r\n\r\n");
                let mut resp = Vec::new();
                if stream.read_to_end(&mut resp).is_ok() {
                    let s = String::from_utf8_lossy(&resp).into_owned();
                    if s.contains("guest-published-ok") {
                        return s;
                    }
                }
            }
            thread::sleep(Duration::from_millis(30));
        }
        panic!("timed out connecting to published host port {host_pub_port}");
    });

    // Serve two requests inside guest in case first probe raced before nc listen bound.
    let guest_srv_cmd = concat!(
        "i=0; while [ $i -lt 3 ]; do ",
        "printf 'HTTP/1.0 200 OK\\r\\nContent-Length: 19\\r\\nConnection: close\\r\\n\\r\\nguest-published-ok\\n' ",
        "| busybox nc -l -p 18080 > /dev/null 2>&1 && exit 0; ",
        "i=$((i+1)); ",
        "done"
    );
    let pub_run = run(&[
        "-s",
        "netbase",
        "-p",
        &pub_arg,
        "-T",
        "15",
        "-c",
        guest_srv_cmd,
    ]);
    assert!(
        pub_run.status.success(),
        "publish run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&pub_run.stdout),
        String::from_utf8_lossy(&pub_run.stderr)
    );
    let got_pub = client_thread.join().unwrap();
    assert!(
        got_pub.contains("guest-published-ok"),
        "expected guest-published-ok response, got: {got_pub:?}"
    );

    let _ = fs::remove_dir_all(&home);
}
