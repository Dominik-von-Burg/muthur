//! The calls to Slack's Web API and the open connection. Certificates are checked by the operating system, as in a browser. No error
//! contains a token, an address or anything Slack was sent: the address of a connection is a secret too.
use mu_core::credentials::Secret;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

const PATIENCE: Duration = Duration::from_secs(15);
/// How long one look for a new message takes.
const LOOK: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub enum Trouble {
    /// Slack did not answer, or asks for patience: why.
    Away(String),
    /// Slack's own code for why it refused.
    Says(String),
}

impl Trouble {
    pub fn why(self) -> String {
        match self {
            Self::Away(why) => why,
            Self::Says(c) if c == "channel_not_found" || c == "not_in_channel" => format!("Slack does not find the channel, or the app is not a member of it ({c})"),
            Self::Says(c) if c == "missing_scope" => "the Slack app may not do this (missing_scope): install it again with the scopes of the setup instructions".into(),
            Self::Says(c) => format!("Slack refused ({c})"),
        }
    }
}

pub struct Web {
    agent: ureq::Agent,
    tls: Arc<rustls::ClientConfig>,
    api: &'static str,
    /// Slack asked for patience until then.
    quiet: Mutex<Option<Instant>>,
}

fn away(why: &str) -> Trouble {
    Trouble::Away(format!("Slack cannot be reached: {why}"))
}

/// In words that hold nothing of the call.
fn failed(e: &ureq::Error) -> Trouble {
    away(match e {
        ureq::Error::Timeout(_) => "no answer in time",
        ureq::Error::HostNotFound => "its address was not found",
        ureq::Error::Rustls(_) | ureq::Error::Tls(_) => "its certificate was not accepted",
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => "the proxy refused",
        ureq::Error::Json(_) => "the answer was not from Slack",
        _ => "the connection failed",
    })
}

impl Web {
    pub fn new(api: &'static str) -> Result<Web, String> {
        use rustls_platform_verifier::BuilderVerifierExt;
        // the other one needs more programs to build
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .and_then(|b| b.with_platform_verifier())
            .map_err(|_| "this computer's certificates cannot be read")?
            .with_no_client_auth();
        let https = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).unversioned_rustls_crypto_provider(provider).build();
        // no redirect is followed: the token goes to Slack and nowhere else
        let config = ureq::Agent::config_builder().tls_config(https).timeout_global(Some(PATIENCE)).http_status_as_error(false).max_redirects(0).build();
        Ok(Web { agent: config.into(), tls: Arc::new(tls), api, quiet: Mutex::new(None) })
    }

    pub fn call(&self, method: &str, token: &Secret, body: &Value) -> Result<Value, Trouble> {
        let quiet = || self.quiet.lock().unwrap_or_else(|e| e.into_inner());
        if quiet().is_some_and(|t| Instant::now() < t) {
            return Err(Trouble::Away("Slack asked for fewer messages".into()));
        }
        let mut r = self
            .agent
            .post(format!("{}/{method}", self.api))
            .header("Authorization", format!("Bearer {}", token.expose()))
            .header("Content-Type", "application/json; charset=utf-8")
            .send(body.to_string())
            .map_err(|e| failed(&e))?;
        if r.status().as_u16() == 429 {
            let secs = r.headers().get("Retry-After").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(30u64);
            *quiet() = Some(Instant::now() + Duration::from_secs(secs.min(300)));
            return Err(Trouble::Away("Slack asked for fewer messages".into()));
        }
        if r.status().as_u16() >= 500 {
            return Err(away("it reports a fault of its own"));
        }
        let v: Value = r.body_mut().read_json().map_err(|e| failed(&e))?;
        if v["ok"] == true {
            return Ok(v);
        }
        let code = v["error"].as_str().filter(|c| c.len() <= 60 && c.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
        Err(Trouble::Says(code.unwrap_or("no reason given").into()))
    }

    /// Open a connection for what people do in the messages, until Slack said hello.
    pub fn open(&self, app: &Secret) -> Result<Socket, Trouble> {
        let answer = self.call("apps.connections.open", app, &json!({}))?;
        let url = answer["url"].as_str().unwrap_or_default();
        let uri: tungstenite::http::Uri = url.parse().map_err(|_| away("it named no address"))?;
        let host = uri.host().unwrap_or_default().to_string();
        let tls = uri.scheme_str() == Some("wss");
        // only a test's own Slack goes without TLS
        if self.api.starts_with("https:") && !(tls && host.ends_with(".slack.com")) {
            return Err(away("it named a foreign address"));
        }
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let all = (host.as_str(), port).to_socket_addrs().map_err(|_| away("its address was not found"))?;
        let tcp = all.into_iter().find_map(|a| TcpStream::connect_timeout(&a, PATIENCE).ok()).ok_or_else(|| away("the connection failed"))?;
        let tcp = Shared(Arc::new(tcp));
        let wait = tcp.0.clone();
        wait.set_write_timeout(Some(PATIENCE)).and_then(|()| wait.set_read_timeout(Some(PATIENCE))).map_err(|_| away("the connection failed"))?;
        let stream: Box<dyn Stream> = if tls {
            let name = rustls::pki_types::ServerName::try_from(host).map_err(|_| away("it named no address"))?;
            let session = rustls::ClientConnection::new(self.tls.clone(), name).map_err(|_| away("the connection failed"))?;
            Box::new(rustls::StreamOwned::new(session, tcp))
        } else {
            Box::new(tcp)
        };
        let (ws, _) = tungstenite::client(uri, stream).map_err(|_| away("the connection failed"))?;
        let mut s = Socket { ws, heard: Instant::now(), pinged: Instant::now() };
        while s.next().map_err(|_| away("the connection failed"))?.ok_or_else(|| away("it did not say hello"))?["type"] != "hello" {}
        wait.set_read_timeout(Some(LOOK)).map_err(|_| away("the connection failed"))?;
        Ok(s)
    }
}

/// The one socket, for its stream and for setting how long that waits: on Windows a timeout set on a clone (`try_clone`) does not
/// hold for the original, which then waits for ever.
pub struct Shared(pub Arc<TcpStream>);

impl Read for Shared {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(b)
    }
}

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

pub struct Socket {
    ws: WebSocket<Box<dyn Stream>>,
    /// When anything arrived last.
    pub heard: Instant,
    pub pinged: Instant,
}

impl Socket {
    /// The next message; Slack is told that it arrived. None: there is none right now. Err: the connection is over.
    pub fn next(&mut self) -> Result<Option<Value>, ()> {
        let m = match self.ws.read() {
            Ok(m) => m,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
            Err(_) => return Err(()),
        };
        self.heard = Instant::now();
        let Message::Text(t) = m else { return Ok(Some(Value::Null)) };
        let v: Value = serde_json::from_str(&t).unwrap_or_default();
        if let Some(id) = v["envelope_id"].as_str() {
            // within three seconds, so before anything else is done with it
            self.ws.send(Message::text(json!({"envelope_id": id}).to_string())).map_err(drop)?;
        }
        Ok(Some(v))
    }

    pub fn ping(&mut self) {
        self.pinged = Instant::now();
        // a broken connection shows at the next look
        self.ws.send(Message::Ping(Default::default())).ok();
    }
}
