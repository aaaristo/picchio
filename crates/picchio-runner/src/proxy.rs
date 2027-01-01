//! The only way from Chrome to the network. It looks up every name itself, refuses everything that isn't a public
//! address, and connects to exactly the address it checked, so a name that changes its address gains nothing.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

const MAX_HEAD: usize = 64 * 1024;
const CONNECT: Duration = Duration::from_secs(10);
const HEAD: Duration = Duration::from_secs(30);
/// A connection without any traffic for this long is closed.
const IDLE: Duration = Duration::from_secs(120);
const MAX_CONNECTIONS: usize = 256;

type Lookup = dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> + Send + Sync;

/// What the browser may reach.
#[derive(Clone)]
pub struct Rules {
    /// If not empty, only these websites and everything below them: `example.com` includes `www.example.com`.
    pub websites: Vec<String>,
    /// How much all pages of a run may receive together.
    pub max_bytes: u64,
    lookup: Arc<Lookup>,
    /// Names with an address that isn't checked, for the website of the tests.
    fixed: HashMap<String, SocketAddr>,
}

static TEST_WEBSITES: OnceLock<HashMap<String, SocketAddr>> = OnceLock::new();

/// Only for tests: names with an address that isn't checked, for all runs of this process. The first call counts.
#[doc(hidden)]
pub fn set_test_websites(all: HashMap<String, SocketAddr>) {
    let _ = TEST_WEBSITES.set(all);
}

impl Default for Rules {
    fn default() -> Self {
        let lookup = |host: String, port| -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
            Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
        };
        let fixed = TEST_WEBSITES.get().cloned().unwrap_or_default();
        Rules { websites: Vec::new(), max_bytes: 2 << 30, lookup: Arc::new(lookup), fixed }
    }
}

impl Rules {
    /// Only these websites and everything below them, or every public one if there are none.
    pub fn only(websites: Vec<String>) -> Self {
        Rules { websites, ..Self::default() }
    }

    /// Only for tests: this name leads to this address, whatever it is.
    #[doc(hidden)]
    pub fn with_test_website(mut self, host: &str, at: SocketAddr) -> Self {
        self.fixed.insert(host.to_owned(), at);
        self
    }

    pub(crate) fn is_test_website(&self, host: &str) -> bool {
        self.fixed.contains_key(host)
    }

    pub fn allows(&self, host: &str) -> bool {
        self.websites.is_empty() || self.websites.iter().any(|w| belongs_to(host, w))
    }

    async fn addresses(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        if !self.allows(host) {
            return Err(format!("{host} is not one of the allowed websites"));
        }
        if let Some(at) = self.fixed.get(host) {
            return Ok(vec![*at]);
        }
        if port < 1024 && port != 80 && port != 443 {
            return Err(format!("port {port} is not for websites"));
        }
        let found = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => (self.lookup)(host.to_owned(), port).await.map_err(|_| format!("there is no website {host}"))?,
        };
        let public: Vec<_> = found.into_iter().filter(|a| is_public(a.ip())).collect();
        match public.is_empty() {
            true => Err(format!("{host} has no public address")),
            false => Ok(public),
        }
    }
}

/// Whether `host` is `website` or below it.
pub fn belongs_to(host: &str, website: &str) -> bool {
    let (host, website) = (host.trim_end_matches('.').to_ascii_lowercase(), website.trim_end_matches('.').to_ascii_lowercase());
    host == website || host.strip_suffix(&website).is_some_and(|rest| rest.ends_with('.'))
}

/// Whether an address belongs to the internet, and not to this computer, its network or its cloud.
pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => public_v6(a),
    }
}

fn public_v4(a: Ipv4Addr) -> bool {
    let [x, y, z, _] = a.octets();
    let special = a.is_private()
        || a.is_loopback()
        || a.is_link_local() // also the metadata of all clouds
        || a.is_documentation()
        || x == 0
        || (x == 100 && (64..128).contains(&y)) // networks of providers
        || (x == 192 && y == 0 && z == 0)
        || (x == 192 && y == 88 && z == 99)
        || (x == 198 && (y == 18 || y == 19))
        || x >= 224 // to many, and reserved
        || a == Ipv4Addr::new(168, 63, 129, 16); // Azure's own services, on an address that looks public
    !special
}

fn public_v6(a: Ipv6Addr) -> bool {
    let s = a.segments();
    // everything outside 2000::/3 is special, also addresses that contain an IPv4 address
    s[0] & 0xe000 == 0x2000
        && !(s[0] == 0x2001 && s[1] < 0x0200) // Teredo and others
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && s[0] != 0x2002 // contains an IPv4 address
        && !(s[0] == 0x3fff && s[1] < 0x1000)
}

/// A running proxy. It ends when this is dropped.
pub struct Proxy {
    pub address: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

struct Shared {
    rules: Rules,
    received: AtomicU64,
    /// Why a host was refused, to explain an error of a page.
    refused: Mutex<HashMap<String, String>>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    pub async fn start(rules: Rules) -> io::Result<Proxy> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared { rules, received: AtomicU64::new(0), refused: Mutex::default() });
        let s = shared.clone();
        let task = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            loop {
                let Ok(place) = places.clone().acquire_owned().await else { return };
                tokio::select! {
                    c = listener.accept() => match c {
                        Ok((client, _)) => {
                            let s = s.clone();
                            open.spawn(async move {
                                let _ = s.serve(client).await; // whoever is gone doesn't need an answer
                                drop(place);
                            });
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    },
                }
                while open.try_join_next().is_some() {}
            }
        });
        Ok(Proxy { address, shared, task })
    }

    /// Why this host was refused, if it was.
    pub fn refusal(&self, host: &str) -> Option<String> {
        self.shared.refused.lock().unwrap_or_else(|p| p.into_inner()).get(host).cloned()
    }

    pub fn is_full(&self) -> bool {
        self.shared.is_full()
    }
}

struct Head {
    method: String,
    target: String,
    rest: Vec<u8>,
    /// What came after the head.
    body: Vec<u8>,
}

async fn read_head(c: &mut TcpStream) -> io::Result<Option<Head>> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_owned());
    let mut b = Vec::new();
    let end = loop {
        let from = b.len().saturating_sub(3);
        if c.read_buf(&mut b).await? == 0 {
            return if b.is_empty() { Ok(None) } else { Err(bad("the request ends early")) };
        }
        if let Some(i) = b[from..].windows(4).position(|w| w == b"\r\n\r\n") {
            break from + i + 4;
        }
        if b.len() > MAX_HEAD {
            return Err(bad("the request is too long"));
        }
    };
    let body = b.split_off(end);
    let line = b.windows(2).position(|w| w == b"\r\n").ok_or_else(|| bad("no request"))?;
    let first = std::str::from_utf8(&b[..line]).map_err(|_| bad("no request"))?.to_owned();
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(bad("no request")) };
    Ok(Some(Head { method: method.to_owned(), target: target.to_owned(), rest: b.split_off(line + 2), body }))
}

impl Shared {
    fn is_full(&self) -> bool {
        self.received.load(Ordering::Relaxed) > self.rules.max_bytes
    }

    async fn serve(&self, mut client: TcpStream) -> io::Result<()> {
        let Ok(head) = tokio::time::timeout(HEAD, read_head(&mut client)).await else { return Ok(()) };
        let Some(head) = head? else { return Ok(()) };
        let connect = head.method == "CONNECT";
        let address = if connect { format!("https://{}", head.target) } else { head.target.clone() };
        let url = match url::Url::parse(&address) {
            Ok(u) if connect || u.scheme() == "http" => u,
            _ => return refuse(&mut client, "400 Bad Request", "this is a proxy for websites").await,
        };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return refuse(&mut client, "400 Bad Request", "no host").await;
        };
        if self.is_full() {
            return refuse(&mut client, "403 Forbidden", "the run has received too much").await;
        }
        let addresses = match self.rules.addresses(host, port).await {
            Ok(a) => a,
            Err(why) => {
                self.refused.lock().unwrap_or_else(|p| p.into_inner()).insert(host.to_owned(), why.clone());
                return refuse(&mut client, "403 Forbidden", &why).await;
            }
        };
        let Some(mut server) = reach(&addresses).await else {
            return refuse(&mut client, "502 Bad Gateway", "the website does not answer").await;
        };
        if connect {
            client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
        } else {
            server.write_all(&request(&head, &url)).await?;
        }
        server.write_all(&head.body).await?;
        self.pass_on(client, server).await
    }

    async fn pass_on(&self, client: TcpStream, server: TcpStream) -> io::Result<()> {
        let ((mut from_client, mut to_client), (mut from_server, mut to_server)) = (client.into_split(), server.into_split());
        let none = AtomicU64::new(0);
        let up = copy(&mut from_client, &mut to_server, &none, u64::MAX);
        let down = copy(&mut from_server, &mut to_client, &self.received, self.rules.max_bytes);
        tokio::pin!(up, down);
        tokio::select! {
            // the answer may still be on its way
            r = &mut up => { r?; down.await }
            r = &mut down => r,
        }
    }
}

async fn copy(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin), count: &AtomicU64, max: u64) -> io::Result<()> {
    let mut b = vec![0; 32 * 1024];
    loop {
        let Ok(n) = tokio::time::timeout(IDLE, from.read(&mut b)).await else { return Ok(()) };
        let n = n?;
        if n == 0 || count.fetch_add(n as u64, Ordering::Relaxed) > max {
            return to.shutdown().await;
        }
        to.write_all(&b[..n]).await?;
    }
}

async fn reach(addresses: &[SocketAddr]) -> Option<TcpStream> {
    for a in addresses {
        if let Ok(Ok(s)) = tokio::time::timeout(CONNECT, TcpStream::connect(a)).await {
            let _ = s.set_nodelay(true);
            return Some(s);
        }
    }
    None
}

/// The request as the website expects it. One for each connection, so that none can go to another website.
fn request(head: &Head, url: &url::Url) -> Vec<u8> {
    let path = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let mut out = format!("{} {path} HTTP/1.1\r\n", head.method).into_bytes();
    for line in head.rest.split_inclusive(|b| *b == b'\n') {
        let name = line.split(|b| *b == b':').next().unwrap_or_default().to_ascii_lowercase();
        if line != b"\r\n" && !matches!(name.as_slice(), b"connection" | b"proxy-connection" | b"proxy-authorization" | b"keep-alive") {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out
}

async fn refuse(client: &mut TcpStream, status: &str, why: &str) -> io::Result<()> {
    let text = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{why}", why.len());
    client.write_all(text.as_bytes()).await?;
    client.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses() {
        let refused = [
            "127.0.0.1", "0.0.0.0", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "169.254.170.2", "100.100.100.200", "168.63.129.16", "192.0.0.192", "198.18.0.1",
            "224.0.0.1", "255.255.255.255", "::", "::1", "::ffff:127.0.0.1", "::ffff:169.254.169.254", "::127.0.0.1", "64:ff9b::a9fe:a9fe", "fd00:ec2::254", "fe80::1", "ff02::1",
            "2002:7f00:1::", "2001:0:1::", "2001:db8::1",
        ];
        for a in refused {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
        for a in ["1.1.1.1", "93.184.216.34", "172.32.0.1", "100.128.0.1", "2606:4700:4700::1111", "2a00:1450:4001::1", "::ffff:1.1.1.1"] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn websites_below_another() {
        assert!(belongs_to("example.com", "example.com") && belongs_to("WWW.example.com.", "example.com"));
        assert!(!belongs_to("badexample.com", "example.com") && !belongs_to("example.com.evil.net", "example.com"));
    }

    async fn ask(p: &Proxy, request: &str) -> String {
        let mut c = TcpStream::connect(p.address).await.unwrap();
        c.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut out)).await.unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Answers every connection with what it got.
    async fn echo() -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                tokio::spawn(async move {
                    let h = read_head(&mut c).await.unwrap().unwrap();
                    let body = format!("{} {}\n{}", h.method, h.target, String::from_utf8_lossy(&h.rest));
                    c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                });
            }
        });
        at
    }

    #[tokio::test]
    async fn refuses_internal_addresses_in_every_spelling() {
        let p = Proxy::start(Rules::default()).await.unwrap();
        for host in ["127.0.0.1", "localhost", "2130706433", "0x7f.1", "0177.0.0.1", "169.254.169.254", "[::1]", "[::ffff:169.254.169.254]", "127.1"] {
            assert!(ask(&p, &format!("GET http://{host}/ HTTP/1.1\r\n\r\n")).await.starts_with("HTTP/1.1 403"), "{host}");
            assert!(ask(&p, &format!("CONNECT {host}:443 HTTP/1.1\r\n\r\n")).await.starts_with("HTTP/1.1 403"), "{host}");
        }
        assert!(p.refusal("127.0.0.1").unwrap().contains("no public address"));
        assert!(ask(&p, "CONNECT 1.1.1.1:25 HTTP/1.1\r\n\r\n").await.contains("port 25"));
        assert!(ask(&p, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.starts_with("HTTP/1.1 400"));
        assert!(ask(&p, "GET ftp://example.com/ HTTP/1.1\r\n\r\n").await.starts_with("HTTP/1.1 400"));
    }

    #[tokio::test]
    async fn a_name_with_internal_and_public_addresses() {
        let secret = echo().await;
        let rules = Rules { lookup: Arc::new(move |_, _| Box::pin(async move { Ok(vec![secret]) })), ..Default::default() };
        let p = Proxy::start(rules).await.unwrap();
        assert!(ask(&p, "GET http://rebind.example/ HTTP/1.1\r\n\r\n").await.starts_with("HTTP/1.1 403"));
        let rules = Rules { lookup: Arc::new(move |_, _| Box::pin(async move { Ok(vec![secret, "93.184.216.34:80".parse().unwrap()]) })), ..Default::default() };
        assert_eq!(rules.addresses("both.example", 80).await.unwrap(), vec!["93.184.216.34:80".parse().unwrap()]);
    }

    #[tokio::test]
    async fn passes_requests_on() {
        let at = echo().await;
        let p = Proxy::start(Rules::default().with_test_website("a.test", at)).await.unwrap();
        let out = ask(&p, "GET http://a.test/x?y=1 HTTP/1.1\r\nHost: a.test\r\nProxy-Connection: keep-alive\r\nCookie: c\r\n\r\n").await;
        assert!(out.contains("GET /x?y=1\n") && out.contains("Cookie: c") && out.contains("Connection: close") && !out.contains("Proxy-"), "{out}");
        assert!(ask(&p, "CONNECT a.test:443 HTTP/1.1\r\n\r\nGET /inside HTTP/1.1\r\n\r\n").await.contains("GET /inside"));
    }

    #[tokio::test]
    async fn limits() {
        let at = echo().await;
        let mut rules = Rules::default().with_test_website("a.test", at).with_test_website("b.test", at);
        rules.websites = vec!["a.test".into()];
        rules.max_bytes = 10;
        let p = Proxy::start(rules).await.unwrap();
        assert!(ask(&p, "GET http://b.test/ HTTP/1.1\r\n\r\n").await.contains("not one of the allowed"));
        ask(&p, "GET http://a.test/ HTTP/1.1\r\n\r\n").await;
        assert!(p.is_full());
        assert!(ask(&p, "GET http://a.test/ HTTP/1.1\r\n\r\n").await.starts_with("HTTP/1.1 403"));
    }
}
