#![allow(dead_code)]
//! E2E/統合テスト共通: 常駐HTTPサーバ、E2Eゲート、fixture。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub struct Route {
    pub path: &'static str,
    pub body: Vec<u8>,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub delay_ms: u64,
    /// `Content-Length`を本文の長さと別に宣言する（本文の途中で切れる応答を作る）。
    pub declared_len: Option<usize>,
    /// ステータス行のステータス部（例: `302 Found`）。
    pub status: &'static str,
}

impl Route {
    pub fn html(path: &'static str, body: impl Into<String>) -> Self {
        Route {
            path,
            body: body.into().into_bytes(),
            content_type: "text/html; charset=utf-8",
            headers: vec![],
            delay_ms: 0,
            declared_len: None,
            status: "200 OK",
        }
    }

    /// `location`へ転送する空応答。
    pub fn redirect(path: &'static str, status: &'static str, location: impl Into<String>) -> Self {
        Route {
            path,
            body: Vec::new(),
            content_type: "text/html; charset=utf-8",
            headers: vec![("Location", location.into())],
            delay_ms: 0,
            declared_len: None,
            status,
        }
    }
}

pub struct Server {
    pub port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    /// `path`宛に届いた要求ヘッダ全文（受信順、小文字化済み）
    pub fn requests_to(&self, path: &str) -> Vec<String> {
        let line = format!("{path} http/1.1");
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.lines().next().is_some_and(|l| l.ends_with(&line)))
            .cloned()
            .collect()
    }
}

/// テストごとにaccept loopを畳む。listenerスレッドをプロセス終了まで残さない。
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // accept待ちをほどくために自分へ1本つなぐ。
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// 任意回数の要求に応答するサーバ。ルートはArcで共有し、接続ごとの複製をしない。
pub fn start(routes: Vec<Route>) -> Server {
    start_with(|_| routes)
}

/// 自分のポート番号をルートに埋め込みたいとき用
pub fn start_with(routes: impl FnOnce(u16) -> Vec<Route>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    // 本文はポートが決まる前に作るので、自分自身を指す絶対URLは`{origin}`と書いておく。
    let origin = format!("http://127.0.0.1:{port}");
    let routes: Vec<Route> = routes(port)
        .into_iter()
        .map(|r| Route {
            body: with_origin(r.body, &origin),
            ..r
        })
        .collect();
    let routes = Arc::new(routes);
    let stop_t = stop.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_t = requests.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_t.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else {
                // EMFILE等で連続失敗したときに空転しない。
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let (routes, requests) = (routes.clone(), requests_t.clone());
            thread::spawn(move || serve_one(stream, &routes, &requests));
        }
    });
    Server {
        port,
        stop,
        requests,
    }
}

fn with_origin(body: Vec<u8>, origin: &str) -> Vec<u8> {
    const MARK: &[u8] = b"{origin}";
    if !body.windows(MARK.len()).any(|w| w == MARK) {
        return body;
    }
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body.as_slice();
    while !rest.is_empty() {
        if rest.starts_with(MARK) {
            out.extend_from_slice(origin.as_bytes());
            rest = &rest[MARK.len()..];
        } else {
            out.push(rest[0]);
            rest = &rest[1..];
        }
    }
    out
}

fn serve_one(mut stream: TcpStream, routes: &[Route], requests: &Mutex<Vec<String>>) {
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    requests.lock().unwrap().push(req.to_ascii_lowercase());
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let path_only = path.split('?').next().unwrap_or("/");
    match routes.iter().find(|r| r.path == path_only) {
        Some(r) => {
            let (body, ct, headers, delay) = (&r.body, r.content_type, &r.headers, r.delay_ms);
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            let mut head = format!(
                "HTTP/1.1 {}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n",
                r.status,
                r.declared_len.unwrap_or(body.len())
            );
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
        None => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
    let _ = stream.flush();
}

pub static E2E_LOCK: Mutex<()> = Mutex::new(());

/// WEBGRAB_E2E=1で有効。CI下で未設定なら失敗、それ以外は理由を出してskip。
pub fn e2e_enabled() -> bool {
    if std::env::var("WEBGRAB_E2E").as_deref() == Ok("1") {
        return true;
    }
    if std::env::var("CI").is_ok() {
        panic!("WEBGRAB_E2E must be set to 1 in CI (render E2E would be silently skipped)");
    }
    eprintln!("skip: set WEBGRAB_E2E=1 to run render E2E (requires Chrome)");
    false
}

fn env_args() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("WEBGRAB_CHROME") {
        v.push("--chrome-path".into());
        v.push(p);
    }
    if std::env::var("WEBGRAB_E2E_NO_SANDBOX").as_deref() == Ok("1") {
        v.push("--no-sandbox".into());
    }
    v
}

fn run(args: Vec<String>) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_webgrab"))
        .args(&args)
        .output()
        .expect("binary runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// 環境変数由来のフラグ（--chrome-path / --no-sandbox）を付けて実行する。
pub fn webgrab(args: &[&str]) -> (i32, String, String) {
    let mut v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    v.extend(env_args());
    run(v)
}

/// 環境変数を無視して実行する（E8用）。
pub fn webgrab_raw(args: &[&str]) -> (i32, String, String) {
    run(args.iter().map(|s| s.to_string()).collect())
}

// htmdはMarkdownの強調記号と衝突しないよう本文中の`_`を`\_`にエスケープする。
// 番兵はstdout/JSONの`markdown`フィールドとcontainsで突き合わせるため、
// エスケープされないハイフン区切りにする（SENTINEL_GZIP/SENTINEL_DOMはmarkdown化を経ずに
// exit codeのみで判定するためアンダースコアのまま、fixture生成コマンドとREADMEの文字列と一致させる）。
pub const SENTINEL_FAST: &str = "SENTINEL-FAST-1a2b";
pub const SENTINEL_SLOW: &str = "SENTINEL-SLOW-3c4d";
pub const SENTINEL_XHR: &str = "SENTINEL-XHR-5e6f";
pub const SENTINEL_STATIC: &str = "SENTINEL-STATIC-7a8b";
pub const SENTINEL_SHORT: &str = "SENTINEL-SHORT-9c0d";
pub const SENTINEL_GZIP: &str = "SENTINEL_GZIP_9f3c";
pub const SENTINEL_DOM: &str = "SENTINEL_DOM_2e4f";

fn article(sentinel: &str) -> String {
    let para = "これはJavaScriptで後から挿入された本文です。抽出アルゴリズムが本文と認識できる十分な長さの日本語文章を用意しています。さらに文章を続けて厚みを持たせます。";
    format!(
        "<article><h1>記事 {sentinel}</h1><p>{para}</p><p>{para}</p><p>{para}</p><p>{para}</p></article>"
    )
}

fn csr(path: &'static str, delay_ms: u64, placeholder: &str, sentinel: &str) -> Route {
    let art = article(sentinel).replace('\'', "\\'");
    Route::html(
        path,
        format!(
            "<html><head><meta charset=\"utf-8\"><title>CSR</title></head><body><div id=\"app\">{placeholder}</div>\
         <script>setTimeout(function(){{document.getElementById('app').innerHTML='{art}';}},{delay_ms});</script></body></html>"
        ),
    )
}

pub fn csr_fast() -> Route {
    csr("/csr_fast", 500, "", SENTINEL_FAST)
}
pub fn csr_slow() -> Route {
    csr("/csr_slow", 2500, "読み込み中...", SENTINEL_SLOW)
}

pub fn csr_xhr() -> Vec<Route> {
    let page = Route::html(
        "/csr_xhr",
        "<html><head><meta charset=\"utf-8\"><title>XHR</title></head><body><div id=\"app\"></div>\
        <script>fetch('/api/data').then(function(r){return r.text()}).then(function(t){document.getElementById('app').innerHTML=t;});</script></body></html>",
    );
    let api = Route {
        path: "/api/data",
        body: article(SENTINEL_XHR).into_bytes(),
        content_type: "text/html; charset=utf-8",
        headers: vec![],
        delay_ms: 1000,
        declared_len: None,
        status: "200 OK",
    };
    vec![page, api]
}

pub fn redirect(path: &'static str, to: String) -> Route {
    Route {
        headers: vec![("Location", to)],
        status: "302 Found",
        ..Route::html(path, "")
    }
}

pub fn static_article() -> Route {
    Route::html(
        "/static",
        format!(
            "<html><head><meta charset=\"utf-8\"><title>static</title></head><body>{}</body></html>",
            article(SENTINEL_STATIC)
        ),
    )
}

/// 静的150文字前後の本文。JSは20文字のシェルに置換する（JSチャレンジ模擬）。
pub fn short_static() -> Route {
    Route::html(
        "/short",
        format!(
            "<html><head><meta charset=\"utf-8\"><title>short</title></head><body><article id=\"a\"><p>これは百五十文字程度の短い本文です {SENTINEL_SHORT}。抽出器が本文として認識できる長さはありますが二百文字には届きません。エスカレーション判定の境界を確認するための固定文です。末尾。</p></article>\
         <script>document.getElementById('a').innerHTML='<p>Please enable JS.</p>';</script></body></html>"
        ),
    )
}

/// 200で返るbot判定画面（約250字の英文）。
pub fn block_page() -> Route {
    Route::html(
        "/blocked",
        page(
            "Just a moment...",
            "<main><h1>One more step</h1><p>We need to verify you are human before you can open this page. \
             This check runs automatically and usually finishes within a few seconds. Keep this tab open, \
             make sure cookies and JavaScript are enabled, and the page will reload on its own as soon as \
             the check succeeds. Contact the site owner if this keeps happening.</p></main>",
        ),
    )
}

/// bot判定の語を含む2,500字以上の解説記事。
pub fn long_captcha_article() -> Route {
    let para = "<p>Some sites show a page that says checking your browser before they let a visitor in. \
                This article explains how those interstitial pages work, why operators deploy them, and \
                what an automated client can do when it meets one during an ordinary fetch.</p>";
    Route::html(
        "/captcha-article",
        page(
            "How bot checks work",
            &format!(
                "<article><h1>How bot checks work</h1>{}</article>",
                para.repeat(12)
            ),
        ),
    )
}

const FILLER: &str = "Members get early access to new chapters, a reading list that syncs across devices, \
                      and a weekly digest of stories picked by our editors. ";

/// タイトルに語が無く、本文の先頭だけに語があるログイン壁。
pub fn body_only_wall() -> Route {
    Route::html(
        "/body-only",
        page(
            "The Weekly Story",
            &format!(
                "<main><p>Sign in to continue reading this story.</p><p>{}</p></main>",
                FILLER.repeat(3)
            ),
        ),
    )
}

/// 定型句の途中にリンクがあるログイン壁。markdownでは`[log in](url)`に分かれる。
pub fn link_wall() -> Route {
    Route::html(
        "/link-wall",
        page(
            "Members",
            &format!(
                "<main><p>Please <a href=\"/login\">log in</a> to continue reading.</p><p>{}</p></main>",
                FILLER.repeat(2)
            ),
        ),
    )
}

/// 可視テキストは2,000字未満だが、タグを含めたHTMLは2,000字を超えるログイン壁。
pub fn tag_heavy_wall() -> Route {
    let rows = "<tr><td><span class=\"plan-name\"><em>Plan</em></span></td><td><span class=\"plan-price\"><em>$5</em></span></td></tr>"
        .repeat(40);
    Route::html(
        "/tag-heavy",
        page(
            "Account",
            &format!(
                "<main><p>You need to log in to continue. {}</p><table>{rows}</table></main>",
                FILLER.repeat(2)
            ),
        ),
    )
}

/// 画像のaltにだけ定型句がある普通の短いページ。
pub fn alt_only_page() -> Route {
    Route::html(
        "/alt-only",
        page(
            "Shop",
            &format!(
                "<main><img src=\"/i.png\" alt=\"Are you a robot illustration\"><p>{}</p></main>",
                FILLER.repeat(3)
            ),
        ),
    )
}

pub fn big_gzip() -> Route {
    Route {
        path: "/big_gzip",
        body: include_bytes!("../fixtures/big_gzip.html.gz").to_vec(),
        content_type: "text/html; charset=utf-8",
        headers: vec![("Content-Encoding", "gzip".to_string())],
        delay_ms: 0,
        declared_len: None,
        status: "200 OK",
    }
}

/// 1KiBの文書で、JSがネットワークを経ずに3MiBのDOMを作る。
pub fn dom_bomb() -> Route {
    Route::html(
        "/dom_bomb",
        format!(
            "<html><head><meta charset=\"utf-8\"><title>dom</title></head><body><div id=\"app\">{SENTINEL_DOM}</div>\
         <script>var s='<p>'+'y'.repeat(1048576)+'</p>';document.getElementById('app').innerHTML=s+s+s;</script></body></html>"
        ),
    )
}

pub const SENTINEL_DIR: &str = "SENTINEL-DIR-1c3e";
pub const SENTINEL_PUSH: &str = "SENTINEL-PUSH-4d6a";
pub const SENTINEL_NOGAIN: &str = "SENTINEL-NOGAIN-8b2f";

fn page(title: &str, body: &str) -> String {
    format!(
        "<html><head><meta charset=\"utf-8\"><title>{title}</title></head><body>{body}</body></html>"
    )
}

/// 転送・遷移の着地点。相対リンク`next.html`で基準URLの解決を確かめる。
pub fn dir_page() -> Route {
    let para = "これはリダイレクト先の本文です。抽出アルゴリズムが本文と認識できる十分な長さの日本語文章を用意しています。さらに文章を続けて厚みを持たせます。";
    Route::html(
        "/dir/page",
        page(
            "dir",
            &format!(
                "<article><h1>記事 {SENTINEL_DIR}</h1><p>{para}</p><p>{para}</p><p>{para}</p>\
                 <p>続きは<a href=\"next.html\">next</a>にあります。</p></article>"
            ),
        ),
    )
}

/// `/old` から `/dir/page` への302転送。
pub fn redirect_old() -> Route {
    Route::redirect("/old", "302 Found", "/dir/page")
}

/// 読み込み中に同期実行される`location.replace`で`/dir/page`へ移る短いページ。
pub fn replace_page() -> Route {
    Route::html(
        "/replace",
        page(
            "replace",
            "<p>読み込み中</p><script>location.replace('/dir/page');</script>",
        ),
    )
}

/// 同一オリジンのまま`history.pushState`でパスを変えるページ。
pub fn push_page() -> Route {
    let para = "これはpushStateでパスだけを変えるページの本文です。抽出アルゴリズムが本文と認識できる十分な長さの日本語文章を用意しています。さらに続けます。";
    Route::html(
        "/push",
        page(
            "push",
            &format!(
                "<article><h1>記事 {SENTINEL_PUSH}</h1><p>{para}</p><p>{para}</p><p>{para}</p></article>\
                 <script>history.pushState({{}}, '', '/dir/pushed');</script>"
            ),
        ),
    )
}

/// 別オリジン（別ポート）へ`location.replace`で移るページ。
pub fn cross_replace(target: &str) -> Route {
    Route::html(
        "/cross",
        page(
            "cross",
            &format!("<p>移動中</p><script>location.replace('{target}');</script>"),
        ),
    )
}

/// 静的本文が200文字未満で、JSが本文をさらに短くしつつ`history.pushState`でパスを変える。
/// `short_static`は他のテストが参照するため、別fixtureにする。
pub fn short_push() -> Route {
    Route::html(
        "/short_push",
        page(
            "short push",
            &format!(
                "<article id=\"a\"><p>これは百五十文字程度の短い本文です {SENTINEL_NOGAIN}。抽出器が本文として認識できる長さはありますが二百文字には届きません。no-gain判定の確認用の固定文です。末尾。</p></article>\
                 <script>document.getElementById('a').innerHTML='<p>短い</p>';history.pushState({{}}, '', '/dir/pushed');</script>"
            ),
        ),
    )
}

#[cfg(test)]
mod server_tests {
    use super::*;
    use std::time::Instant;

    fn get(port: u16, path: &str) -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .unwrap();
        let mut buf = Vec::new();
        c.read_to_end(&mut buf).unwrap();
        String::from_utf8_lossy(&buf).to_string()
    }

    #[test]
    fn shared_routes_serve_repeated_requests() {
        let s = start(vec![
            Route::html("/a", "<p>alpha</p>"),
            Route::html("/b", "<p>beta</p>"),
        ]);
        assert!(get(s.port, "/a").contains("alpha"));
        assert!(get(s.port, "/b").contains("beta"));
        assert!(get(s.port, "/a?q=1").contains("alpha"));
        assert!(get(s.port, "/missing").contains("404"));
    }

    #[test]
    fn dropping_server_stops_accept_loop() {
        let s = start(vec![Route::html("/a", "<p>alpha</p>")]);
        let port = s.port;
        assert!(get(port, "/a").contains("alpha"));
        drop(s);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_err() {
                return;
            }
            assert!(Instant::now() < deadline, "accept loopが止まっていない");
            thread::sleep(Duration::from_millis(20));
        }
    }
}
