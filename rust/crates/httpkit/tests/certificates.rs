#![cfg(feature = "web")]

use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use httpkit::*;
use jskit::rt;

const OPENSSL: &str = "/usr/bin/openssl";

struct Site {
    child: Child,
    port: u16,
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn openssl(folder: &Path, args: &[&str]) {
    let done = Command::new(OPENSSL).args(args).current_dir(folder).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::null()).status();
    assert!(done.unwrap().success(), "{args:?}");
}

fn authority(folder: &Path) {
    openssl(
        folder,
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
            "-days",
            "30",
            "-subj",
            "/CN=httpkit-test-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ],
    );
}

fn issued(folder: &Path, name: &str, host: &str, days: &str) {
    let of = |kind: &str| format!("{name}.{kind}");
    std::fs::write(folder.join(of("ext")), format!("subjectAltName=DNS:{host}\nextendedKeyUsage=serverAuth\n")).unwrap();
    openssl(folder, &["req", "-newkey", "rsa:2048", "-nodes", "-keyout", &of("key"), "-out", &of("csr"), "-subj", &format!("/CN={host}")]);
    openssl(
        folder,
        &[
            "x509",
            "-req",
            "-in",
            &of("csr"),
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-set_serial",
            "7",
            "-out",
            &of("pem"),
            "-extfile",
            &of("ext"),
            "-days",
            days,
        ],
    );
}

fn serve(folder: &Path, name: &str) -> Site {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let child = Command::new(OPENSSL)
        .args(["s_server", "-www", "-quiet", "-accept", &port.to_string(), "-key", &format!("{name}.key"), "-cert", &format!("{name}.pem")])
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let site = Site { child, port };
    for _ in 0..200 {
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return site;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("openssl s_server");
}

async fn asked(site: &Site, roots: &[Vec<u8>]) -> Result<u16, Option<&'static str>> {
    let fetch = WebClient { extra_roots: roots.to_vec(), ..WebClient::new() }.build().unwrap();
    let answer = fetch(FetchRequest::get(format!("https://localhost:{}/", site.port)).timeout(10_000)).await;
    answer.map(|answer| answer.status).map_err(|error| error.downcast_ref::<FetchError>().unwrap().code)
}

#[test]
fn 인증서_실패는_까닭의_코드를_싣는다() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    authority(folder);
    issued(folder, "leaf", "localhost", "30");
    issued(folder, "other", "other.invalid", "30");
    openssl(
        folder,
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "own.key",
            "-out",
            "own.pem",
            "-days",
            "30",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
        ],
    );
    let (own, leaf, other) = (serve(folder, "own"), serve(folder, "leaf"), serve(folder, "other"));
    let roots = [std::fs::read(folder.join("ca.pem")).unwrap()];
    rt::run(async {
        assert_eq!(asked(&own, &[]).await, Err(Some("DEPTH_ZERO_SELF_SIGNED_CERT")));
        assert_eq!(asked(&leaf, &[]).await, Err(Some("UNABLE_TO_VERIFY_LEAF_SIGNATURE")));
        assert_eq!(asked(&leaf, &roots).await, Ok(200));
        assert_eq!(asked(&other, &roots).await, Err(Some("ERR_TLS_CERT_ALTNAME_INVALID")));
    });
}
