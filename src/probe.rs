//! Server mode: does the tunnel's public address lead to our webhook? Asked from outside, as GitHub does it: the
//! name comes from a public name server (the one of the network may remember for half an hour that a new name did not
//! exist yet), and the request goes through Cloudflare. A signed ping with a random word proves that the
//! answer is from this manager.

use crate::hook;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(10);
/// By their numbers: no name has to be looked up for them.
const NAME_SERVERS: [&str; 2] = ["https://1.1.1.1/dns-query", "https://8.8.8.8/resolve"];

#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
    /// The ping has come in here.
    Ok,
    /// Somebody answered with this status, but the ping has not come in.
    Status(u16),
    /// Nobody knows the name (yet).
    NoName,
    /// The name is known, but nothing answers.
    NoAnswer(String),
    /// This machine cannot ask at all; that says nothing about the tunnel.
    Blind(String),
}

impl Reach {
    /// For the web UI, which has the words for it.
    pub fn code(&self) -> &'static str {
        match self {
            Reach::Ok => "ok",
            // Cloudflare: the tunnel's end does not reach the service behind it
            Reach::Status(502 | 504) => "origin",
            // Cloudflare: no tunnel is connected for this name
            Reach::Status(530) => "no_tunnel",
            Reach::Status(404) => "no_route",
            Reach::Status(401) => "secret",
            Reach::Status(_) => "status",
            Reach::NoName => "no_name",
            Reach::NoAnswer(_) => "no_answer",
            Reach::Blind(_) => "blind",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Reach::Status(s) => format!("HTTP {s}"),
            Reach::NoAnswer(e) | Reach::Blind(e) => e.chars().take(200).collect(),
            _ => String::new(),
        }
    }
}

/// The addresses in the answer of a name server (JSON, as Cloudflare and Google give it). `None` = no such answer.
fn addresses(v: &Value) -> Option<Vec<IpAddr>> {
    match v["Status"].as_u64()? {
        // 3: there is no such name
        0 | 3 => Some(v["Answer"].as_array().into_iter().flatten().filter(|a| a["type"] == 1).filter_map(|a| a["data"].as_str()?.parse().ok()).collect()),
        _ => None,
    }
}

fn look_up(host: &str) -> Result<Vec<IpAddr>, String> {
    let agent = ureq::AgentBuilder::new().timeout(LIMIT).build();
    let mut why = String::new();
    for server in NAME_SERVERS {
        let answer = agent.get(server).query("name", host).query("type", "A").set("Accept", "application/dns-json").call();
        match answer.map_err(|e| e.to_string()).and_then(|r| r.into_string().map_err(|e| e.to_string())) {
            Ok(t) => {
                if let Some(ips) = serde_json::from_str(&t).ok().as_ref().and_then(addresses) {
                    return Ok(ips);
                }
            }
            Err(e) => why = e,
        }
    }
    Err(why)
}

/// One address of the web, asked at these machines.
pub struct Outside {
    base: String,
    agent: ureq::Agent,
}

impl Outside {
    /// `public` is "https://host". Err: nobody can be asked, or nobody knows the name.
    pub fn find(public: &str) -> Result<Outside, Reach> {
        let agent = || ureq::AgentBuilder::new().timeout(LIMIT).redirects(0);
        // the tests have no Cloudflare
        if let Ok(base) = std::env::var("RM_PROBE_URL") {
            return Ok(Outside { base, agent: agent().build() });
        }
        let host = public.strip_prefix("https://").unwrap_or(public);
        match look_up(host) {
            Ok(ips) if ips.is_empty() => Err(Reach::NoName),
            Ok(ips) => {
                let all: Vec<SocketAddr> = ips.into_iter().map(|ip| SocketAddr::new(ip, 443)).collect();
                Ok(Outside { base: public.into(), agent: agent().resolver(move |_: &str| Ok(all.clone())).build() })
            }
            // no public name server from here: then the one of this network
            Err(e) if std::net::ToSocketAddrs::to_socket_addrs(&(host, 443)).is_err() => Err(Reach::Blind(e)),
            Err(_) => Ok(Outside { base: public.into(), agent: agent().build() }),
        }
    }

    /// The status of an answer.
    pub fn status(&self, method: &str, path: &str, sign: Option<&str>, body: &str) -> Result<u16, String> {
        status(self.agent.request(method, &format!("{}{path}", self.base)), sign, body)
    }

    /// A signed ping.
    pub fn ping(&self, secret: &str) -> Reach {
        let Ok(word) = crate::tunnel::random_hex(16) else { return Reach::Blind("random".into()) };
        let body = json!({ "rm_probe": word }).to_string();
        match self.status("POST", hook::PATH, Some(&hook::sign(secret, body.as_bytes())), &body) {
            Ok(_) if hook::probe_arrived(&word) => Reach::Ok,
            Ok(s) => Reach::Status(s),
            Err(e) => Reach::NoAnswer(e),
        }
    }
}

fn status(r: ureq::Request, sign: Option<&str>, body: &str) -> Result<u16, String> {
    let r = r.set("User-Agent", "runner-manager").set("X-GitHub-Event", "ping");
    let r = if let Some(s) = sign { r.set("X-Hub-Signature-256", s) } else { r };
    match if body.is_empty() { r.call() } else { r.send_string(body) } {
        Ok(a) => Ok(a.status()),
        Err(ureq::Error::Status(s, _)) => Ok(s),
        Err(e) => Err(e.to_string()),
    }
}

/// The listener itself, without the tunnel: it has to refuse what is not signed.
pub fn listener(at: SocketAddr) -> Result<u16, String> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    status(agent.post(&format!("http://{at}{}", hook::PATH)), None, "{}")
}

/// Name and ping at once.
pub fn reach(public: &str, secret: &str) -> Reach {
    Outside::find(public).map_or_else(|e| e, |o| o.ping(secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_answer_of_a_name_server() {
        let yes = json!({ "Status": 0, "Answer": [{ "type": 5, "data": "x.example.com." }, { "type": 1, "data": "104.16.230.132" }, { "type": 1, "data": "104.16.231.132" }] });
        assert_eq!(addresses(&yes).unwrap().len(), 2);
        assert_eq!(addresses(&json!({ "Status": 3, "Authority": [] })), Some(vec![]));
        assert_eq!(addresses(&json!({ "Status": 0 })), Some(vec![]));
        // the server has a problem: no word about the name
        assert_eq!((addresses(&json!({ "Status": 2 })), addresses(&json!({}))), (None, None));
    }

    #[test]
    fn every_answer_has_its_reason() {
        let code = |s| Reach::Status(s).code();
        assert_eq!((code(502), code(530), code(404), code(401), code(200)), ("origin", "no_tunnel", "no_route", "secret", "status"));
        assert_eq!((Reach::Status(502).detail().as_str(), Reach::NoName.code(), Reach::Blind("x".into()).detail().as_str()), ("HTTP 502", "no_name", "x"));
    }
}
