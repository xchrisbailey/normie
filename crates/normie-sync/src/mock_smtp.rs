//! Reusable in-process Tokio mock SMTP server harness for integration tests.

use base64::Engine as _;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, oneshot};

/// Authentication mode expected by [`MockSmtpServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockSmtpAuthMode {
    None,
    PlainOrLogin { user: String, password: String },
    XOauth2 { user: String, token: String },
}

/// Configuration for [`MockSmtpServer`].
#[derive(Debug, Clone)]
pub struct MockSmtpConfig {
    pub auth: MockSmtpAuthMode,
}

impl Default for MockSmtpConfig {
    fn default() -> Self {
        Self {
            auth: MockSmtpAuthMode::None,
        }
    }
}

/// One SMTP transaction recorded by [`MockSmtpServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSmtpMessage {
    pub mail_from: String,
    pub rcpt_to: Vec<String>,
    pub raw_data: Vec<u8>,
}

/// Shared inspectable and fault-injectable state of [`MockSmtpServer`].
#[derive(Debug, Default)]
pub struct MockSmtpState {
    pub received: Vec<CapturedSmtpMessage>,
    pub auth_attempts: Vec<String>,
    pub next_rcpt_error: Option<(u16, String)>,
    pub next_data_error: Option<(u16, String)>,
}

/// In-process mock SMTP server bound to `127.0.0.1:0` for testing `SmtpSender` and the scheduler.
pub struct MockSmtpServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockSmtpState>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for MockSmtpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl MockSmtpServer {
    /// Starts a mock SMTP server on an ephemeral localhost port.
    pub async fn start(config: MockSmtpConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(MockSmtpState::default()));
        let state_bg = Arc::clone(&state);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept = listener.accept() => {
                        let Ok((stream, _)) = accept else {
                            break;
                        };
                        let cfg = config.clone();
                        let st = Arc::clone(&state_bg);
                        tokio::spawn(async move {
                            let _ = handle_connection(stream, cfg, st).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            state,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn state(&self) -> &Arc<Mutex<MockSmtpState>> {
        &self.state
    }
}

fn extract_bracket_addr(arg: &str) -> String {
    let trimmed = arg.trim();
    if let Some(open) = trimmed.find('<')
        && let Some(rel_close) = trimmed[open + 1..].find('>')
    {
        return trimmed[open + 1..open + 1 + rel_close].trim().to_string();
    }
    trimmed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

async fn read_line_crlf(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(Some(line))
}

async fn handle_connection(
    stream: TcpStream,
    config: MockSmtpConfig,
    state: Arc<Mutex<MockSmtpState>>,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    write_half
        .write_all(b"220 mock-smtp.local ESMTP ready\r\n")
        .await?;
    write_half.flush().await?;

    let mut authenticated = matches!(config.auth, MockSmtpAuthMode::None);
    let mut mail_from: Option<String> = None;
    let mut rcpt_to: Vec<String> = Vec::new();

    while let Some(line) = read_line_crlf(&mut reader).await? {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("EHLO") {
            let auth_line = match &config.auth {
                MockSmtpAuthMode::None => None,
                MockSmtpAuthMode::PlainOrLogin { .. } => Some("250 AUTH PLAIN LOGIN\r\n"),
                MockSmtpAuthMode::XOauth2 { .. } => Some("250 AUTH XOAUTH2\r\n"),
            };
            if let Some(auth) = auth_line {
                write_half.write_all(b"250-mock-smtp.local\r\n").await?;
                write_half.write_all(b"250-8BITMIME\r\n").await?;
                write_half.write_all(auth.as_bytes()).await?;
            } else {
                write_half.write_all(b"250-mock-smtp.local\r\n").await?;
                write_half.write_all(b"250 8BITMIME\r\n").await?;
            }
            write_half.flush().await?;
        } else if upper.starts_with("HELO") {
            write_half.write_all(b"250 mock-smtp.local\r\n").await?;
            write_half.flush().await?;
        } else if upper.starts_with("AUTH ") {
            let rest = line[5..].trim();
            let mut parts = rest.splitn(2, ' ');
            let mech = parts.next().unwrap_or("").to_ascii_uppercase();
            let initial = parts.next().map(str::trim);
            state.lock().await.auth_attempts.push(mech.clone());

            let ok = match (&config.auth, mech.as_str()) {
                (
                    MockSmtpAuthMode::XOauth2 { user, token },
                    "XOAUTH2",
                ) => {
                    let b64 = if let Some(init) = initial {
                        init.to_string()
                    } else {
                        write_half.write_all(b"334 \r\n").await?;
                        write_half.flush().await?;
                        read_line_crlf(&mut reader).await?.unwrap_or_default()
                    };
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64.trim())
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                    let expected = format!("user={user}\x01auth=Bearer {token}\x01\x01");
                    decoded == expected
                }
                (
                    MockSmtpAuthMode::PlainOrLogin { user, password },
                    "PLAIN",
                ) => {
                    let b64 = if let Some(init) = initial {
                        init.to_string()
                    } else {
                        write_half.write_all(b"334 \r\n").await?;
                        write_half.flush().await?;
                        read_line_crlf(&mut reader).await?.unwrap_or_default()
                    };
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64.trim())
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                    let expected_a = format!("\0{user}\0{password}");
                    let expected_b = format!("{user}\0{user}\0{password}");
                    decoded == expected_a || decoded == expected_b
                }
                (
                    MockSmtpAuthMode::PlainOrLogin { user, password },
                    "LOGIN",
                ) => {
                    write_half.write_all(b"334 VXNlcm5hbWU6\r\n").await?;
                    write_half.flush().await?;
                    let u_b64 = read_line_crlf(&mut reader).await?.unwrap_or_default();
                    write_half.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
                    write_half.flush().await?;
                    let p_b64 = read_line_crlf(&mut reader).await?.unwrap_or_default();
                    let got_u = base64::engine::general_purpose::STANDARD
                        .decode(u_b64.trim())
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default();
                    let got_p = base64::engine::general_purpose::STANDARD
                        .decode(p_b64.trim())
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default();
                    got_u == *user && got_p == *password
                }
                _ => false,
            };

            if ok {
                authenticated = true;
                write_half.write_all(b"235 2.7.0 Accepted\r\n").await?;
            } else {
                write_half
                    .write_all(b"535 5.7.8 Authentication credentials invalid\r\n")
                    .await?;
            }
            write_half.flush().await?;
        } else if upper.starts_with("MAIL FROM:") {
            if !authenticated {
                write_half
                    .write_all(b"530 5.7.0 Authentication required\r\n")
                    .await?;
            } else {
                mail_from = Some(extract_bracket_addr(&line[10..]));
                rcpt_to.clear();
                write_half.write_all(b"250 2.1.0 OK\r\n").await?;
            }
            write_half.flush().await?;
        } else if upper.starts_with("RCPT TO:") {
            if mail_from.is_none() {
                write_half.write_all(b"503 Bad sequence\r\n").await?;
            } else if let Some((code, msg)) = state.lock().await.next_rcpt_error.take() {
                write_half
                    .write_all(format!("{code} {msg}\r\n").as_bytes())
                    .await?;
            } else {
                rcpt_to.push(extract_bracket_addr(&line[8..]));
                write_half.write_all(b"250 2.1.5 OK\r\n").await?;
            }
            write_half.flush().await?;
        } else if upper == "DATA" {
            let Some(from) = mail_from.take() else {
                write_half.write_all(b"503 Bad sequence\r\n").await?;
                write_half.flush().await?;
                continue;
            };
            let to = std::mem::take(&mut rcpt_to);
            write_half
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await?;
            write_half.flush().await?;

            let mut raw_data = Vec::new();
            let mut line_buf = Vec::new();
            loop {
                line_buf.clear();
                let n = reader.read_until(b'\n', &mut line_buf).await?;
                if n == 0 {
                    return Ok(());
                }
                if line_buf == b".\r\n" || line_buf == b".\n" {
                    break;
                }
                if line_buf.starts_with(b".") {
                    raw_data.extend_from_slice(&line_buf[1..]);
                } else {
                    raw_data.extend_from_slice(&line_buf);
                }
            }
            let mut st = state.lock().await;
            if let Some((code, msg)) = st.next_data_error.take() {
                write_half
                    .write_all(format!("{code} {msg}\r\n").as_bytes())
                    .await?;
            } else {
                st.received.push(CapturedSmtpMessage {
                    mail_from: from,
                    rcpt_to: to,
                    raw_data,
                });
                write_half
                    .write_all(b"250 2.0.0 OK queued\r\n")
                    .await?;
            }
            write_half.flush().await?;
        } else if upper == "RSET" {
            mail_from = None;
            rcpt_to.clear();
            write_half.write_all(b"250 2.0.0 Reset\r\n").await?;
            write_half.flush().await?;
        } else if upper == "NOOP" {
            write_half.write_all(b"250 2.0.0 OK\r\n").await?;
            write_half.flush().await?;
        } else if upper == "QUIT" {
            write_half.write_all(b"221 2.0.0 Bye\r\n").await?;
            write_half.flush().await?;
            break;
        } else {
            write_half
                .write_all(b"500 5.5.1 Unknown command\r\n")
                .await?;
            write_half.flush().await?;
        }
    }

    Ok(())
}
