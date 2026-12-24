//! The HTTP side: one blocking client that sends a request exactly as given and sorts
//! the answer into a definite one or an unknown outcome.

use crate::output::clean;
use crate::settings::{Server, Settings};
use reqwest::blocking::Client as Http;
use reqwest::redirect::Policy;
use serde_json::Value;
use std::time::Duration;

/// How long one request may take, connection included.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How long a request that uploads a whole snapshot may take.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// How long connecting may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The header that carries a write's id.
pub const IDEMPOTENCY_KEY: &str = "Idempotency-Key";

/// The header a session sends its claim id in on reads.
pub const CLAIM_ID: &str = "claim-id";

/// An HTTP method the API uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    /// The HTTP method's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }

    fn http(self) -> reqwest::Method {
        match self {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        }
    }
}

/// What came back.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The server answered with something other than a 5xx.
    Definite { status: u16, body: Vec<u8> },
    /// A timeout, a dropped connection or a 5xx: the write may or may not have happened.
    Unknown { reason: String },
    /// The request could not be built, so nothing was sent.
    NotSent { reason: String },
}

/// Why a command failed.
#[derive(Debug)]
pub enum Failure {
    /// Refused before anything was sent, or a local problem.
    Local(String),
    /// The server answered with an error.
    Api { status: u16, body: Value },
    /// The outcome is unknown; the rerun line has been printed.
    Unknown,
    /// A write still to be sent went instead of this command, and its result has been
    /// printed.
    Replayed,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Local(message)
    }
}

/// The API as commands see it. Tests stand in their own.
pub trait Api {
    /// Sends one request whose body is of the media type `content_type`.
    fn send_as(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        write_id: Option<&str>,
        content_type: &str,
    ) -> Answer;

    /// Sends one request with a JSON body.
    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        write_id: Option<&str>,
    ) -> Answer {
        self.send_as(method, path, body, write_id, "application/json")
    }

    /// The server the requests go to.
    fn server(&self) -> &Server;

    /// A read of plain text: the body of a 2xx `text/plain` answer, or the failure.
    fn get_text(&self, path: &str) -> Result<String, Failure> {
        self.get_as(path, "text/plain")
    }

    /// A read of UTF-8 text of the media type `media` (such as `text/plain`): the body of
    /// a 2xx answer of that type, or the failure. Only the real client reads text;
    /// stand-ins refuse.
    fn get_as(&self, path: &str, media: &str) -> Result<String, Failure> {
        Err(Failure::Local(format!("cannot read {path} as {media}")))
    }

    /// A read that sends `claim_id` in the `claim-id` header, so the server can tell the
    /// card's holder. Only the real client sends it; stand-ins refuse, so none reads
    /// without the claim by mistake.
    fn get_claimed(&self, path: &str, claim_id: &str) -> Result<Value, Failure> {
        let _ = claim_id;
        Err(Failure::Local(format!(
            "cannot read {path} with a claim id"
        )))
    }

    /// A read: the JSON body of a 2xx answer, or the failure.
    fn get(&self, path: &str) -> Result<Value, Failure> {
        match self.send(Method::Get, path, None, None) {
            Answer::Definite { status, body } => parse(status, &body),
            Answer::Unknown { reason } | Answer::NotSent { reason } => Err(Failure::Local(reason)),
        }
    }
}

/// The JSON of a definite answer: the value on 2xx, an API failure otherwise.
pub fn parse(status: u16, body: &[u8]) -> Result<Value, Failure> {
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body).unwrap_or_else(|_| Value::from(String::from_utf8_lossy(body)))
    };
    if (200..300).contains(&status) {
        Ok(value)
    } else {
        Err(Failure::Api {
            status,
            body: value,
        })
    }
}

/// Refuses a server a token may not go to: plain `http://` off loopback.
pub fn token_allowed(server: &Server) -> Result<(), String> {
    if server.may_carry_token() {
        return Ok(());
    }
    Err(format!(
        "refusing to send a token to {} over plain http://; use https:// or a loopback address",
        server.as_str()
    ))
}

/// The real client.
pub struct Client {
    server: Server,
    token: String,
    access: Option<(String, String)>,
    http: Http,
    /// How long each request may take, when not [`TIMEOUT`].
    timeout: Option<Duration>,
}

impl Client {
    /// A client for `settings`. Refuses without a token, and refuses to send a token to a
    /// plain `http://` server that is not on a loopback address.
    pub fn new(settings: &Settings) -> Result<Client, String> {
        let token = settings.token.clone().ok_or(
            "no token for this server: run `cardplan login --server URL` or set CARDPLAN_TOKEN",
        )?;
        Client::with_token(&settings.server, token, settings)
    }

    /// A client that sends `token` to `server`.
    pub fn with_token(
        server: &Server,
        token: String,
        settings: &Settings,
    ) -> Result<Client, String> {
        Client::build(server, token, settings, None)
    }

    fn build(
        server: &Server,
        token: String,
        settings: &Settings,
        proxy: Option<reqwest::Proxy>,
    ) -> Result<Client, String> {
        token_allowed(server)?;
        // Access headers go to HTTPS servers only.
        let access = settings
            .access
            .as_ref()
            .filter(|_| server.is_https())
            .map(|a| (a.client_id.clone(), a.client_secret.clone()));
        // No redirects: a redirect could carry the token or the Access headers to
        // another host, or downgrade to plain HTTP.
        let mut builder = Http::builder();
        if let Some(proxy) = proxy {
            builder = builder.proxy(proxy);
        }
        // Plain HTTP goes to loopback only, and never through a proxy: a proxy would
        // carry the token in cleartext off the machine.
        if !server.is_https() {
            builder = builder.no_proxy();
        }
        let http = builder
            .redirect(Policy::none())
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("cardplan/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot start the HTTP client: {e}"))?;
        Ok(Client {
            server: server.clone(),
            token,
            access,
            http,
            timeout: None,
        })
    }
}

impl Client {
    /// The same client, with each request allowed `timeout` instead.
    pub fn with_timeout(mut self, timeout: Duration) -> Client {
        self.timeout = Some(timeout);
        self
    }

    /// Sends one request that accepts `accept`, with a body of its content type if any;
    /// the answer, and for a definite one the content type it came with.
    fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<(&[u8], &str)>,
        write_id: Option<&str>,
        accept: &str,
        claim_id: Option<&str>,
    ) -> (Answer, Option<String>) {
        let mut request = self
            .http
            .request(method.http(), self.server.url(path))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, accept);
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        if let Some((id, secret)) = &self.access {
            request = request.header("CF-Access-Client-Id", id);
            // Marked sensitive, like the bearer token, so it never shows in debug output.
            match reqwest::header::HeaderValue::from_str(secret) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    request = request.header("CF-Access-Client-Secret", value);
                }
                Err(_) => {
                    let reason = "CARDPLAN_ACCESS_CLIENT_SECRET cannot go in a header".into();
                    return (Answer::NotSent { reason }, None);
                }
            }
        }
        if let Some(id) = write_id {
            request = request.header(IDEMPOTENCY_KEY, id);
        }
        if let Some(claim) = claim_id {
            // Marked sensitive: a claim id lets its holder write the card.
            match reqwest::header::HeaderValue::from_str(claim) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    request = request.header(CLAIM_ID, value);
                }
                Err(_) => {
                    let reason = "the claim id cannot go in a header".into();
                    return (Answer::NotSent { reason }, None);
                }
            }
        }
        if let Some((body, content_type)) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(body.to_vec());
        }
        let answer = match request.send() {
            Err(e) if e.is_builder() => Answer::NotSent {
                reason: format!("the request could not be built: {e}"),
            },
            // A connection that never opened, even by timing out, carried nothing.
            Err(e) if e.is_connect() => Answer::NotSent {
                reason: format!("cannot reach the server: {e}"),
            },
            Err(e) if e.is_timeout() => Answer::Unknown {
                reason: "the request timed out".into(),
            },
            Err(e) => Answer::Unknown {
                reason: format!("the connection failed: {e}"),
            },
            Ok(response) => {
                let status = response.status().as_u16();
                let kind = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let answer = match response.bytes() {
                    Err(e) => Answer::Unknown {
                        reason: format!("the answer was cut off: {e}"),
                    },
                    Ok(bytes) if status >= 500 => Answer::Unknown {
                        reason: server_error(status, &bytes),
                    },
                    Ok(bytes) => Answer::Definite {
                        status,
                        body: bytes.to_vec(),
                    },
                };
                return (answer, kind);
            }
        };
        (answer, None)
    }
}

impl Api for Client {
    fn send_as(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        write_id: Option<&str>,
        content_type: &str,
    ) -> Answer {
        let body = body.map(|b| (b, content_type));
        self.exchange(method, path, body, write_id, "application/json", None)
            .0
    }

    fn server(&self) -> &Server {
        &self.server
    }

    fn get_claimed(&self, path: &str, claim_id: &str) -> Result<Value, Failure> {
        let accept = "application/json";
        match self
            .exchange(Method::Get, path, None, None, accept, Some(claim_id))
            .0
        {
            Answer::Definite { status, body } => parse(status, &body),
            Answer::Unknown { reason } | Answer::NotSent { reason } => Err(Failure::Local(reason)),
        }
    }

    fn get_as(&self, path: &str, media: &str) -> Result<String, Failure> {
        let (answer, kind) = self.exchange(Method::Get, path, None, None, media, None);
        let (status, body) = match answer {
            Answer::Definite { status, body } => (status, body),
            Answer::Unknown { reason } | Answer::NotSent { reason } => {
                return Err(Failure::Local(reason));
            }
        };
        if !(200..300).contains(&status) {
            return parse(status, &body).map(|_| unreachable!("a status outside 2xx fails"));
        }
        let typed = kind.is_some_and(|t| {
            let got = t.split(';').next().unwrap_or("").trim();
            got.eq_ignore_ascii_case(media)
        });
        if !typed {
            return Err(Failure::Local(format!(
                "{} answered without the {media} cardplan sends, so this is not cardplan's answer: check the server address",
                self.server.as_str()
            )));
        }
        String::from_utf8(body)
            .map_err(|_| Failure::Local(format!("the server's {media} is not UTF-8")))
    }
}

/// A 5xx answer in words, with the error code and message the server sent, if any,
/// cleaned as in a table cell.
fn server_error(status: u16, body: &[u8]) -> String {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let said = match (value["code"].as_str(), value["message"].as_str()) {
        (Some(code), Some(message)) => format!("the server answered {status} {code}: {message}"),
        (Some(code), None) => format!("the server answered {status} {code}"),
        _ => format!("the server answered {status}"),
    };
    clean(&said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn settings(server: &str) -> Settings {
        Settings {
            server: Server::parse(server).unwrap(),
            token: Some("secret".into()),
            access: None,
            default_project: None,
        }
    }

    #[test]
    fn no_client_sends_a_token_to_plain_http_off_loopback() {
        let err = Client::new(&settings("http://plan.example")).err().unwrap();
        assert!(err.contains("plain http://"), "{err}");
        assert!(Client::new(&settings("http://127.0.0.1:9")).is_ok());
        assert!(Client::new(&settings("https://plan.example")).is_ok());
    }

    #[test]
    fn no_client_without_a_token() {
        let mut s = settings("https://plan.example");
        s.token = None;
        assert!(Client::new(&s).err().unwrap().contains("cardplan login"));
    }

    #[test]
    fn access_headers_go_to_https_servers_only() {
        let mut s = settings("http://localhost:9");
        s.access = Some(crate::settings::Access {
            client_id: "id".into(),
            client_secret: "secret".into(),
        });
        let plain = Client::new(&s).unwrap();
        assert!(plain.access.is_none());
        s.server = Server::parse("https://plan.example").unwrap();
        assert!(Client::new(&s).unwrap().access.is_some());
    }

    #[test]
    fn error_answers_keep_their_json() {
        let Err(Failure::Api { status, body }) = parse(409, br#"{"code":"version_conflict"}"#)
        else {
            panic!("expected an API failure");
        };
        assert_eq!(status, 409);
        assert_eq!(body["code"], "version_conflict");
        assert_eq!(parse(200, b"").unwrap(), Value::Null);
    }

    /// Serves one connection on a loopback port: reads the request, then answers with
    /// `reply` (or drops the connection when it is `None`). Returns the port and the
    /// request as received.
    fn serve_once(reply: Option<&'static str>) -> (u16, std::thread::JoinHandle<String>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            if let Some(reply) = reply {
                stream.write_all(reply.as_bytes()).unwrap();
            }
            String::from_utf8_lossy(&buf).to_string()
        });
        (port, handle)
    }

    fn local(port: u16) -> Client {
        Client::new(&settings(&format!("http://127.0.0.1:{port}"))).unwrap()
    }

    #[test]
    fn a_write_goes_out_with_its_id_token_and_exact_body() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        ));
        let body = br#"{"slug":"demo"}"#;
        let answer = local(port).send(Method::Post, "/api/v1/projects", Some(body), Some("w-1"));
        assert_eq!(
            answer,
            Answer::Definite {
                status: 201,
                body: b"{}".to_vec()
            }
        );
        let request = server.join().unwrap().to_ascii_lowercase();
        assert!(
            request.starts_with("post /api/v1/projects http/1.1"),
            "{request}"
        );
        assert!(
            request.contains("authorization: bearer secret"),
            "{request}"
        );
        assert!(request.contains("idempotency-key: w-1"), "{request}");
        assert!(request.ends_with(r#"{"slug":"demo"}"#), "{request}");
        assert!(
            request.contains("content-type: application/json"),
            "{request}"
        );
    }

    #[test]
    fn a_body_goes_out_with_the_media_type_it_is_sent_as() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        ));
        let answer = local(port).send_as(
            Method::Post,
            "/api/v1/plans/demo/r/apply",
            Some(b"cards: []\n"),
            Some("w-5"),
            "application/yaml",
        );
        assert!(
            matches!(answer, Answer::Definite { status: 200, .. }),
            "{answer:?}"
        );
        let request = server.join().unwrap().to_ascii_lowercase();
        assert!(
            request.contains("content-type: application/yaml"),
            "{request}"
        );
        assert!(request.ends_with("cards: []\n"), "{request}");
    }

    #[test]
    fn a_5xx_or_a_dropped_connection_is_an_unknown_outcome() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        ));
        let answer = local(port).send(Method::Post, "/api/v1/projects", Some(b"{}"), Some("w-2"));
        assert!(matches!(answer, Answer::Unknown { .. }), "{answer:?}");
        server.join().unwrap();
        let (port, server) = serve_once(None);
        let answer = local(port).send(Method::Post, "/api/v1/projects", Some(b"{}"), Some("w-3"));
        assert!(matches!(answer, Answer::Unknown { .. }), "{answer:?}");
        server.join().unwrap();
    }

    #[test]
    fn a_server_nobody_listens_on_got_nothing() {
        // Port 1 (tcpmux) is privileged and unused, so the connection is refused; a port
        // bound and dropped here could be handed to a test running alongside.
        let port = 1;
        let answer = local(port).send(Method::Post, "/api/v1/projects", Some(b"{}"), Some("w-4"));
        assert!(matches!(answer, Answer::NotSent { .. }), "{answer:?}");
    }

    #[test]
    fn redirects_are_not_followed() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: https://elsewhere.example/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        ));
        let answer = local(port).send(Method::Get, "/api/v1/projects", None, None);
        assert_eq!(
            answer,
            Answer::Definite {
                status: 307,
                body: vec![]
            }
        );
        server.join().unwrap();
    }

    #[test]
    fn plain_http_to_loopback_never_goes_through_a_proxy() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        ));
        // A proxy nobody listens on: a request through it would fail.
        let dead = reqwest::Proxy::all("http://127.0.0.1:9").unwrap();
        let s = settings(&format!("http://127.0.0.1:{port}"));
        let client = Client::build(&s.server, "secret".into(), &s, Some(dead)).unwrap();
        let answer = client.send(Method::Get, "/api/v1/projects", None, None);
        assert!(
            matches!(answer, Answer::Definite { status: 200, .. }),
            "{answer:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn a_plain_text_read_takes_only_cardplans_plain_text() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: 3\r\nconnection: close\r\n\r\nhi\n",
        ));
        assert_eq!(local(port).get_text("/p").unwrap(), "hi\n");
        server.join().unwrap();
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plainx\r\ncontent-length: 6\r\nconnection: close\r\n\r\n<html>",
        ));
        let err = local(port).get_text("/p").unwrap_err();
        assert!(matches!(err, Failure::Local(m) if m.contains("not cardplan's answer")));
        server.join().unwrap();
        let (port, server) = serve_once(Some(
            "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 20\r\nconnection: close\r\n\r\n{\"code\":\"not_found\"}",
        ));
        let err = local(port).get_text("/p").unwrap_err();
        assert!(matches!(err, Failure::Api { status: 404, .. }));
        server.join().unwrap();
        let (port, server) = serve_once(Some(
            "HTTP/1.1 502 Bad Gateway\r\ncontent-type: text/html\r\ncontent-length: 6\r\nconnection: close\r\n\r\n<html>",
        ));
        let err = local(port).get_text("/p").unwrap_err();
        assert!(
            matches!(&err, Failure::Local(m) if m == "the server answered 502"),
            "{err:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn a_typed_read_takes_only_that_media_type() {
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-type: application/yaml; charset=utf-8\r\ncontent-length: 5\r\nconnection: close\r\n\r\na: 1\n",
        ));
        assert_eq!(
            local(port).get_as("/p", "application/yaml").unwrap(),
            "a: 1\n"
        );
        let request = server.join().unwrap();
        assert!(
            request
                .lines()
                .any(|l| l.eq_ignore_ascii_case("accept: application/yaml")),
            "{request}"
        );
        let (port, server) = serve_once(Some(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\nconnection: close\r\n\r\na: 1\n",
        ));
        let err = local(port).get_as("/p", "application/yaml").unwrap_err();
        assert!(
            matches!(&err, Failure::Local(m) if m.contains("without the application/yaml cardplan sends")),
            "{err:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn a_5xx_keeps_the_servers_code_and_message() {
        assert_eq!(
            server_error(500, br#"{"code":"internal","message":"the server failed"}"#),
            "the server answered 500 internal: the server failed"
        );
        assert_eq!(server_error(502, b"<html>"), "the server answered 502");
    }

    #[test]
    fn a_5xx_reason_is_cleaned() {
        assert_eq!(
            server_error(
                502,
                r#"{"code":"x\u001b[2J","message":"a\u001b]0;t\u0007\nb\u202e"}"#.as_bytes()
            ),
            "the server answered 502 x?[2J: a?]0;t??b?"
        );
        assert_eq!(
            server_error(500, r#"{"code":"x\u009b"}"#.as_bytes()),
            "the server answered 500 x?"
        );
    }
}
