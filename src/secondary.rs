//! Registration is independent of LIST VAR. A stalled login or heartbeat must
//! never delay the poll that reports FSD, nor turn good telemetry into a loss.
use crate::{
    config::{Nut, Secrets},
    log,
    monitor::Live,
    nut,
};
use anyhow::{Result, ensure};
use std::{path::Path, sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpStream,
    sync::watch,
    time::{sleep, timeout},
};

struct Login(BufReader<TcpStream>);

impl Drop for Login {
    fn drop(&mut self) {
        // Also covers worker replacement and runtime shutdown. If the socket
        // is blocked or broken, closing TCP releases the server's login.
        let _ = self.0.get_ref().try_write(b"LOGOUT\n");
    }
}

pub const REGISTERED: &str = "Registered";
const TIMEOUT: Duration = Duration::from_secs(5);

async fn login(n: &Nut, secrets: &Secrets) -> Result<Login> {
    timeout(TIMEOUT, async {
        let mut socket = nut::connect(n, secrets).await?;
        ensure!(
            nut::query(&mut socket, &format!("LOGIN {}", n.ups)).await? == "OK",
            "Secondary login refused. Check upsmon secondary permissions."
        );
        Ok::<_, anyhow::Error>(Login(socket))
    })
    .await
    .map_err(|_| anyhow::anyhow!("Secondary login timed out"))?
}

pub async fn check(n: &Nut, secrets: &Secrets) -> Result<()> {
    login(n, secrets).await.map(drop)
}

async fn session(n: &Nut, secrets: &Secrets, dir: &Path, live: &Mutex<Live>) -> Result<()> {
    let mut login = login(n, secrets).await?;
    status(dir, live, REGISTERED);
    let count = format!("NUMLOGINS {}", n.ups);
    loop {
        tokio::select! {
            _ = login.0.fill_buf() => anyhow::bail!("Secondary connection closed"),
            _ = sleep(Duration::from_secs(15)) => {}
        }
        let reply = timeout(
            TIMEOUT,
            nut::exchange(&mut login.0, &format!("GET {count}")),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Secondary heartbeat timed out"))??;
        // LOGIN already succeeded. A server can restrict NUMLOGINS or
        // reject it while the driver is offline and still be connected.
        // Error codes can be followed by optional server details.
        let code = reply
            .strip_prefix("ERR ")
            .and_then(|s| s.split_ascii_whitespace().next());
        if matches!(
            code,
            Some(
                "DATA-STALE"
                    | "DRIVER-NOT-CONNECTED"
                    | "UNKNOWN-COMMAND"
                    | "INVALID-ARGUMENT"
                    | "ACCESS-DENIED"
            )
        ) {
            continue;
        }
        ensure!(
            reply
                .strip_prefix(&format!("{count} "))
                .and_then(|s| s.parse::<u32>().ok())
                .is_some_and(|v| v > 0),
            "Secondary registration unconfirmed"
        );
    }
}

fn status(dir: &Path, live: &Mutex<Live>, message: &str) {
    let mut state = live.lock().unwrap();
    if state.registration != message {
        log::record(dir, format_args!("Secondary: {message}"));
        state.registration = message.into();
    }
}

pub async fn run(
    n: &Nut,
    secrets: &Secrets,
    dir: &Path,
    live: &Mutex<Live>,
    mut released: watch::Receiver<bool>,
) {
    loop {
        if *released.borrow_and_update() {
            status(dir, live, "Released");
            if released.changed().await.is_err() {
                return;
            }
            continue;
        }
        tokio::select! {
            biased;
            changed = released.changed() => {
                if changed.is_err() {
                    return;
                }
                continue;
            }
            Err(error) = session(n,secrets,dir,live) => {
                status(dir,live,&error.to_string());
            }
        }
        tokio::select! {
            _ = released.changed() => {},
            _ = sleep(TIMEOUT) => {},
        }
    }
}

#[tokio::test]
async fn reconnect_and_release() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secrets = Secrets::test();
    let mut n = crate::config::parse(include_str!("../config.example.yaml"), &secrets)
        .unwrap()
        .nut;
    n.host = "127.0.0.1".into();
    n.port = listener.local_addr().unwrap().port();
    n.authenticate = true;
    let live = Mutex::new(Live::default());
    let (tx, rx) = watch::channel(false);
    let test = async {
        // A rejected heartbeat must release the old login and reconnect.
        // Restricted queries on a live session must keep that same socket.
        for (reply, keep) in [
            ("", false),
            ("NUMLOGINS ups 0", false),
            ("NUMLOGINS other 1", false),
            ("NUMLOGINS ups -1", false),
            ("NUMLOGINS ups 1 extra", false),
            ("NUMLOGINS ups 4294967296", false),
            ("ERR UNKNOWN-UPS", false),
            ("ERR ACCESS-DENIED-OTHER", false),
            ("ERR DATA-STALE detail", true),
            ("ERR DRIVER-NOT-CONNECTED", true),
            ("ERR UNKNOWN-COMMAND", true),
            ("ERR ACCESS-DENIED", true),
            ("ERR ACCESS-DENIED policy", true),
            ("ERR INVALID-ARGUMENT", true),
            ("NUMLOGINS ups 2", true),
        ] {
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            for expected in [r#"USERNAME "monitor""#, r#"PASSWORD "a\"b""#, "LOGIN ups"] {
                let mut command = String::new();
                socket.read_line(&mut command).await.unwrap();
                assert_eq!(command.trim(), expected);
                socket.get_mut().write_all(b"OK\n").await.unwrap();
            }
            while live.lock().unwrap().registration != "Registered" {
                sleep(Duration::from_millis(10)).await;
            }
            if reply.is_empty() {
                drop(socket);
                while live.lock().unwrap().registration == "Registered" {
                    sleep(Duration::from_millis(10)).await;
                }
                tokio::time::advance(TIMEOUT).await;
                continue;
            }
            tokio::time::advance(Duration::from_secs(16)).await;
            let mut command = String::new();
            socket.read_line(&mut command).await.unwrap();
            assert_eq!(command, "GET NUMLOGINS ups\n");
            socket
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            // The next heartbeat proves the first reply was consumed.
            // Closing with unread bytes can reset TCP on Windows, hiding
            // LOGOUT from the test peer even though the login was released.
            command.clear();
            socket.read_line(&mut command).await.unwrap();
            if !keep {
                assert_eq!(command, "LOGOUT\n", "{reply}");
                assert_eq!(
                    live.lock().unwrap().registration,
                    "Secondary registration unconfirmed"
                );
                continue;
            }
            assert_eq!(command, "GET NUMLOGINS ups\n", "{reply}");
            tx.send_replace(true);
            command.clear();
            socket.read_line(&mut command).await.unwrap();
            assert_eq!(command, "LOGOUT\n");
            tx.send_replace(false);
        }
        drop(tx);
    };
    tokio::time::pause();
    timeout(Duration::from_secs(600), async {
        tokio::join!(run(&n, &secrets, dir.path(), &live, rx), test);
    })
    .await
    .expect("registration stalled");
}
