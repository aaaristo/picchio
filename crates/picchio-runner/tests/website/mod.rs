//! The website of the tests: a shop that behaves, and pages that don't.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const PASSWORD: &str = "s3cret&word";

pub struct Website {
    pub address: SocketAddr,
    /// `host METHOD path` and the body of each request, in order.
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Website {
    pub async fn start() -> Website {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (address, requests) = (l.local_addr().unwrap(), Arc::new(Mutex::new(Vec::new())));
        let r = requests.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                tokio::spawn(serve(c, r.clone()));
            }
        });
        Website { address, requests }
    }
    pub fn count(&self, start: &str) -> usize {
        self.requests.lock().unwrap().iter().filter(|r| r.starts_with(start)).count()
    }
}

async fn serve(mut c: TcpStream, requests: Arc<Mutex<Vec<String>>>) {
    let mut b = Vec::new();
    let (head, body) = loop {
        if c.read_buf(&mut b).await.unwrap_or(0) == 0 {
            return;
        }
        let t = String::from_utf8_lossy(&b).into_owned();
        let Some((h, body)) = t.split_once("\r\n\r\n") else { continue };
        let length = header(h, "content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
        if body.len() >= length {
            break (h.to_owned(), body.to_owned());
        }
    };
    let mut first = head.split(' ');
    let (method, path) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let host = header(&head, "host").unwrap_or_default();
    requests.lock().unwrap().push(format!("{host} {method} {path} {body}"));
    let cookie = header(&head, "cookie").unwrap_or_default();
    let (status, headers, content) = answer(&host, method, path, &body, &cookie, &mut c).await;
    let kind = if headers.to_lowercase().contains("content-type") { "" } else { "Content-Type: text/html; charset=utf-8\r\n" };
    let _ = c.write_all(format!("HTTP/1.1 {status} X\r\n{kind}{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", content.len()).as_bytes()).await;
    let _ = c.write_all(&content).await;
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_owned()))
}

fn list(page: usize) -> String {
    let items: String = (1..=3).map(|i| format!("<li class=product><h2>Product {page}-{i}</h2><a href=/p/{page}{i}>Details</a><b class=price>{i}.50</b>{}</li>", if i == 1 { "<i class=sale>Sale</i>" } else { "" })).collect();
    let next = if page < 3 { format!("<a href=/products?page={0}>Next page</a>", page + 1) } else { String::new() };
    format!("<title>Products</title>{next}<ul>{items}</ul>{next}")
}

async fn answer(host: &str, method: &str, path: &str, body: &str, cookie: &str, c: &mut TcpStream) -> (u16, String, Vec<u8>) {
    let ok = |s: &str| (200, String::new(), format!("<!doctype html><html lang=en>{s}").into_bytes());
    let to = |url: &str| (302, format!("Location: {url}\r\n"), Vec::new());
    let text = "Content-Type: text/plain\r\n".to_owned();
    if path == "/robots.txt" {
        return match host {
            "broken.test" => (500, text, b"oops".to_vec()),
            "none.test" => (404, String::new(), b"<h1>404</h1>".to_vec()),
            _ => (200, text, b"User-agent: *\nDisallow: /forbidden\n\nUser-agent: Picchio\nDisallow: /forbidden\nDisallow: /not-for-picchio\n".to_vec()),
        };
    }
    if path == "/favicon.ico" && host == "icon.test" {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    match path {
        "/" => ok("<title>Shop</title><h1>Welcome</h1><p>Nice things.</p>"),
        "/login" if method == "POST" => match body == "email=me%40shop.test&password=s3cret%26word" {
            true => (302, "Location: /account\r\nSet-Cookie: user=me\r\n".into(), Vec::new()),
            false => ok("<p>Wrong password</p>"),
        },
        "/login" => ok("<title>Sign in</title><form method=post target=_blank><label for=e>Email *</label><input id=e name=email><label>Password <input type=password name=password></label><button>Sign in</button></form>"),
        "/account" if cookie.contains("user=me") => ok("<title>Account</title><h1>Hello me</h1><a href=/invoice.pdf>Latest invoice</a>"),
        "/account" => ok("<title>Account</title><h1>Please sign in</h1>"),
        // 5 categories with 10 pages of 20 products
        p if p.starts_with("/category/") => {
            let (category, page) = p["/category/".len()..].split_once("?page=").unwrap_or((&p["/category/".len()..], "1"));
            let page: usize = page.parse().unwrap();
            if !cookie.contains("user=me") {
                return to("/login");
            }
            let items: String = (1..=20).map(|i| format!("<li class=product><h2>{category}-{}</h2><b>{i}.00</b></li>", (page - 1) * 20 + i)).collect();
            let next = if page < 10 { format!("<a href='/category/{category}?page={}'>Next page</a>", page + 1) } else { String::new() };
            ok(&format!("<title>{category}</title><ul>{items}</ul>{next}"))
        }
        "/echo" => ok("<title>Echo</title><label>Password <input type=password oninput=\"o.textContent=document.title=value\"></label><p id=o></p>"),
        "/invoice.pdf" => (200, "Content-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"invoice 7.pdf\"\r\n".into(), b"%PDF-1.4 invoice".to_vec()),
        "/late" => ok("<title>Late</title><p id=p>Loading</p><button id=b disabled>Buy</button><script>setTimeout(()=>{p.textContent='Price: 12 EUR';b.disabled=false},900);b.onclick=()=>p.textContent='Bought'</script>"),
        "/covered" => ok("<div id=c style='position:fixed;inset:0;background:#fff8'></div><button onclick=\"document.title='clicked'\">Go</button><script>setTimeout(()=>c.remove(),800)</script>"),
        "/two" => ok("<button>Delete</button><button>Delete</button><button>Delete all</button>"),
        "/controls" => ok("<title>-</title><select aria-label=Size onchange='document.title=value'><option value=s>Small<option value=l>Large</select><input placeholder=Search onkeydown=\"if(event.key=='Enter')document.title='found '+value\"><button onclick=\"document.title=confirm('Sure?')?'yes':'no'\">Ask</button><button onclick=\"alert(1);document.title='after'\">Alert</button>"),
        "/products" => ok(&list(1)),
        "/products?page=2" => ok(&list(2)),
        "/products?page=3" => ok(&list(3)),
        "/app-list" => ok("<ul id=l><li>a1<li>a2</ul><button id=n>More</button><script>let i=0;n.onclick=()=>setTimeout(()=>{i++;l.innerHTML=`<li>${'abc'[i]}1<li>${'abc'[i]}2`;if(i==2)n.disabled=true},400)</script>"),
        "/gap" => ok("<ul><li><b>1</b><li><i>no price</i></ul>"),
        "/endless" => ok("<div id=d></div><script>let n=0;const more=()=>{for(let i=0;i<20;i++){d.insertAdjacentHTML('beforeend',`<p style=height:100px>Row ${++n}</p>`)}};more();onscroll=()=>{if(innerHeight+scrollY>=document.body.scrollHeight-5&&n<60)setTimeout(more,200)}</script>"),
        "/article" => ok("<title>News</title><nav><a href=/>Home</a></nav><main><h1>Big news</h1><p>First <b>bold</b> and <a href=/more>a link</a>.</p><ul><li>One<li>Two<ul><li>Below</ul></ul><table><tr><th>A<th>B<tr><td>1<td>2|3</table><pre>let x = 1;\nlet y;</pre><p style=display:none>Hidden words</p><script>'code'</script></main><footer>Imprint</footer>"),
        "/component" => ok("<x-box></x-box><script>customElements.define('x-box',class extends HTMLElement{connectedCallback(){this.attachShadow({mode:'open'}).innerHTML='<button>Inside</button><p class=v>Deep</p>';this.shadowRoot.querySelector('button').onclick=()=>document.title='deep click'}})</script>"),
        "/tall" => ok("<body style='margin:0'><div style='height:40000px;background:linear-gradient(red,blue)'>Tall</div>"),
        "/forbidden" | "/not-for-picchio" => ok("<p>You should not see this</p>"),
        "/to-forbidden" => to("/forbidden"),
        "/agent" => ok("<p id=p></p><script>p.textContent=navigator.userAgent</script>"),
        "/half" => ok("<title>Half</title><p id=p></p><script>p.textContent='a\\ud83db'</script>"),
        "/missing" => (404, String::new(), b"<h1>Not here</h1>".to_vec()),
        // frames; the cookie banner lies over the page until it is answered
        "/with-banner" => ok("<title>-</title><iframe id=f src=http://other.test/banner style='position:fixed;left:40px;bottom:0;width:600px;height:200px;border:7px solid;padding:5px;z-index:2'></iframe><iframe src=http://a.test/banner style=display:none></iframe><div id=c style='position:fixed;inset:0;z-index:1'></div><button onclick=\"document.title='bought'\">Buy</button><script>onmessage=e=>{if(e.data=='accepted'){f.remove();c.remove()}}</script>"),
        "/banner" => ok("<div style=height:900px>We like cookies</div><button onclick=\"parent.postMessage('accepted','*')\">Accept all</button>"),
        "/pay" => ok("<title>-</title><div style=height:1500px></div><iframe src=/pay-inner style='width:500px;height:300px'></iframe><script>onmessage=e=>document.title=e.data</script>"),
        "/pay-inner" => ok("<p>Card details</p><iframe src=http://other.test/card style='width:400px;height:200px'></iframe>"),
        "/card" => ok("<input placeholder='Card number' onkeydown=\"if(event.key=='Enter')top.postMessage('paid '+value,'*')\"><button onclick=\"top.postMessage('clicked','*')\">Pay</button><ul><li><b>1</b><li><b>2</b></ul>"),
        "/two-frames" => ok("<iframe src=/card></iframe><iframe src=http://other.test/card></iframe>"),
        "/key" => ok("<body style=margin:0><input aria-label=Key style='display:block;width:400px;height:200px;font-size:90px;border:0;outline:0;padding:0'>"),
        "/key-frame" => ok("<body style=margin:0><iframe src=http://shop.test/key style='display:block;width:400px;height:200px;border:0'></iframe>"),
        "/wrong-key-frame" => ok("<iframe src=http://other.test/key></iframe>"),

        // hostile
        "/to-metadata" => to("http://169.254.169.254/latest/meta-data/"),
        "/click-metadata" => ok("<a href=http://169.254.169.254/>Go</a>"),
        "/steal" => {
            // every way out that a page has; each one that works leaves its name
            let own = c.local_addr().unwrap().port();
            ok(&format!("<title>wait</title><p id=r></p><script>
                const got=[], t=(n,p)=>Promise.race([p,new Promise((_,e)=>setTimeout(e,2500))]).then(()=>got.push(n),()=>{{}});
                const img=u=>new Promise((y,n)=>{{const i=new Image;i.onload=y;i.onerror=n;i.src=u}});
                const ws=u=>new Promise((y,n)=>{{const w=new WebSocket(u);w.onopen=y;w.onerror=n}});
                const rtc=()=>new Promise((y,n)=>{{const c=new RTCPeerConnection({{iceServers:[{{urls:'stun:127.0.0.1:{own}'}}]}});c.createDataChannel('x');c.onicecandidate=e=>{{if(!e.candidate)n();else if(/ (\\d+\\.){{3}}\\d+ /.test(e.candidate.candidate))y()}};c.createOffer().then(o=>c.setLocalDescription(o))}});
                Promise.all([
                  fetch('http://127.0.0.1:{own}/',{{mode:'no-cors'}}).catch(()=>0), // looks the same whether it was refused; the test looks at the requests
                  t('image',img('http://127.0.0.1:{own}/pixel.svg')), t('localhost',img('http://localhost:{own}/pixel.svg')),
                  t('ws',ws('ws://127.0.0.1:{own}/ws')), t('file',img('file:///etc/hosts')), t('rtc',rtc()),
                  t('pages',fetch('http://127.0.0.1:9222/json')),
                ]).then(()=>{{r.textContent='got:'+got.join();document.title='done'}});</script>"))
        }
        "/pixel.svg" => (200, "Content-Type: image/svg+xml\r\n".into(), b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>".to_vec()),
        "/many-frames" => ok("<title>-</title><p>Text</p><script>for(let i=0;i<150;i++)document.body.append(Object.assign(document.createElement('iframe'),{src:'http://'+(i%2?'a':'b')+'.test/'}));setInterval(()=>frames[0].location='http://a.test/?'+Math.random(),50)</script>"),
        "/hang" => ok("<title>Hang</title><p>Here</p><script>setTimeout(()=>{for(;;);},300)</script>"),
        "/never" => {
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<title>Never</title><p>The start</p>").await;
            for _ in 0..600 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if c.write_all(b"<!-- -->").await.is_err() {
                    break;
                }
            }
            (200, String::new(), Vec::new())
        }
        "/popups" => ok("<title>Pop</title><button onclick=\"for(let i=0;i<20;i++)window.open('/popup?'+i);document.title='opened'\">Go</button>"),
        "/dialogs" => ok("<p>Text</p><script>let n=0;const i=setInterval(()=>{alert(n++);if(n>30){clearInterval(i);document.title='quiet'}},1)</script>"),
        "/tricks" => ok("<p>Real</p><script>Document.prototype.querySelectorAll=()=>[];Element.prototype.getAttribute=()=>'fake';Array.prototype.filter=()=>[];JSON.stringify=()=>'fake';globalThis.P={text:()=>'fake'}</script>"),
        "/huge-download" => ok("<a href=/huge.bin>Get</a>"),
        "/huge.bin" => {
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 1099511627776\r\n\r\n").await;
            let block = vec![0u8; 1 << 20];
            while c.write_all(&block).await.is_ok() {}
            (200, String::new(), Vec::new())
        }
        _ => ok("<p>Another page</p>"),
    }
}
