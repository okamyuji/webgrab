//! `--map`: sitemapと起点ページのリンクから、起点と同じホストのURL一覧を作る。

use crate::error::{WebgrabError, sanitize_detail};
use crate::fetch::{self, FetchOptions};
use crate::origin_headers::OriginHeaders;
use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;
use url::Url;

/// 取得するsitemapの上限（sitemap indexそのものも1つと数える）。
pub const MAX_SITEMAPS: usize = 20;

/// `start`のホストのsitemapから`<loc>`のURLを`list`へ入れる。sitemapの失敗は警告にして続け、
/// 期限・`bytes_left`・件数の上限に達したら残りを打ち切る。
pub async fn collect(
    start: &str,
    base: &FetchOptions,
    deadline: Instant,
    bytes_left: u64,
    list: &mut UrlList,
) {
    let Ok(start) = Url::parse(start) else {
        return;
    };
    let mut budget = Budget {
        deadline,
        bytes_left,
        home: start.host_str().map(str::to_string),
    };
    let relative = Cell::new(0);
    let mut pending = Pending::default();
    initial_sitemaps(&start, &mut budget, base, &relative, &mut pending).await;
    let mut fetched = 0;
    let mut nested_indexes = 0;
    let mut stopped = false;
    while let Some((url, nested, auth)) = pending.queue.pop_front() {
        if let Some(reason) = budget.stop_reason() {
            warn_skipped(reason, "remaining", pending.remaining() + 1);
            stopped = true;
            break;
        }
        fetched += 1;
        let same_origin = url.origin() == start.origin();
        // 別オリジンのsitemapが選んだURLへ認証済みの要求を出さない
        let auth = auth && same_origin;
        match budget
            .get(&url, base, base.check_robots, same_origin, auth)
            .await
        {
            // indexの子がまたindexならたどらない（1段だけ）。中身も読まない。
            Ok((xml, _)) if nested && kind(&xml) == Kind::Index => nested_indexes += 1,
            Ok((xml, stayed)) => {
                for child in classify(&xml, list, &relative) {
                    pending.offer(child, true, auth && stayed, fetched);
                }
            }
            Err(e) => warn_failed(&url, &e),
        }
    }
    if !stopped && pending.dropped > 0 {
        warn_skipped("limit", "remaining", pending.dropped);
    }
    if pending.gzip > 0 {
        warn_skipped("gzip", "remaining", pending.gzip);
    }
    if nested_indexes > 0 {
        warn_skipped("nested-index", "count", nested_indexes);
    }
    if relative.get() > 0 {
        warn_skipped("relative-url", "count", relative.get());
    }
}

/// `Sitemap:`行と`<loc>`の値を完全なURLとして読む。相対URLは捨てるが、規約どおりでない
/// サイトで一覧が減った理由が分かるように数える。
fn absolute(value: &str, relative: &Cell<usize>) -> Option<Url> {
    match Url::parse(value) {
        Ok(url) => Some(url),
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            relative.set(relative.get() + 1);
            None
        }
        Err(_) => None,
    }
}

/// 理由ごとに1行だけ出す。`remaining`は取得しなかったsitemapの数、`count`は取得した
/// sitemapの中で読み飛ばしたものの数。
fn warn_skipped(reason: &str, key: &str, n: usize) {
    eprintln!("webgrab: warn=sitemap-skipped reason={reason} {key}={n}");
}

/// 取得を待つsitemap。件数の上限に入りきらない分と読まないgzipは数だけ持つ（巨大なindexの子を
/// すべて抱えず、警告も1行にまとめるため）。
#[derive(Default)]
struct Pending {
    /// `(url, nested, auth)`、`auth`は起点のオリジンが挙げたURLか
    queue: VecDeque<(Url, bool, bool)>,
    dropped: usize,
    gzip: usize,
}

impl Pending {
    fn offer(&mut self, url: Url, nested: bool, auth: bool, fetched: usize) {
        if url.path().to_ascii_lowercase().ends_with(".gz") {
            self.gzip += 1;
        } else if fetched + self.queue.len() >= MAX_SITEMAPS {
            self.dropped += 1;
        } else {
            self.queue.push_back((url, nested, auth));
        }
    }

    fn remaining(&self) -> usize {
        self.queue.len() + self.dropped
    }
}

/// robots.txtの`Sitemap:`行が指すsitemap。robots.txtはこの行を読むためだけに取得する
/// （robots.txt自身はrobotsの判定対象にしない）。値は`<loc>`と同じく完全なURLだけを読む。
/// 行が無いか読めなければ`/sitemap.xml`を見る。宣言は1件ずつ`pending`へ渡し、件数の上限を
/// 超えた分は数だけ持つ（大量の`Sitemap:`行をすべて抱えないため）。
async fn initial_sitemaps(
    start: &Url,
    budget: &mut Budget,
    base: &FetchOptions,
    relative: &Cell<usize>,
    pending: &mut Pending,
) {
    let mut declared = false;
    if let Ok(robots_url) = start.join("/robots.txt")
        && let Ok((text, stayed)) = budget.get(&robots_url, base, false, true, false).await
    {
        for url in robots_sitemaps(&text).filter_map(|s| absolute(s, relative)) {
            declared = true;
            pending.offer(url, false, stayed, 0);
        }
    }
    if !declared && let Ok(url) = start.join("/sitemap.xml") {
        pending.offer(url, false, true, 0);
    }
}

/// sitemapの本文を読む。urlsetのURLは`list`へ入れ、indexなら子sitemapを返す。`<loc>`は
/// 完全なURLだけを読む（sitemaps.orgの規約）。相対URLを解決すると、長いsitemapのURLを
/// 基準に短い`<loc>`が何倍にも膨らみ、`--max-bytes`に収まる入力から際限なくメモリを使わせられる。
fn classify<'a>(
    xml: &'a str,
    list: &mut UrlList,
    relative: &'a Cell<usize>,
) -> impl Iterator<Item = Url> + 'a {
    let resolved = locs(xml).filter_map(|l| absolute(&l, relative));
    let children = match kind(xml) {
        Kind::Index => Some(resolved),
        Kind::UrlSet => {
            for u in resolved {
                list.push(u.as_str());
            }
            None
        }
    };
    children.into_iter().flatten()
}

/// 全体の期限と`--max-bytes`の残り。
struct Budget {
    deadline: Instant,
    bytes_left: u64,
    /// 起点のホスト。sitemapの転送はここか今のホストへだけたどる。
    home: Option<String>,
}

impl Budget {
    /// 次のsitemapを取得してはいけない理由。
    fn stop_reason(&self) -> Option<&'static str> {
        if self.bytes_left == 0 {
            Some("max-bytes")
        } else if Instant::now() >= self.deadline {
            Some("timeout")
        } else {
            None
        }
    }

    /// 戻り値の`bool`は、転送の途中で`url`のオリジンを一度も離れなかったか
    /// 残りの期限とバイト数の範囲で`url`を取得し、UTF-8として読む（sitemapの規約はUTF-8）。
    /// `--allow-private`は利用者が起点に与えたものなので、起点と別オリジンの取得には渡さない。
    /// robots.txtやsitemap indexが内部アドレスを指しても、そこへは要求を出さない。
    async fn get(
        &mut self,
        url: &Url,
        base: &FetchOptions,
        check_robots: bool,
        same_origin: bool,
        auth: bool,
    ) -> Result<(String, bool), WebgrabError> {
        let headers = Arc::new(if auth {
            base.headers.fork()
        } else {
            OriginHeaders::parse(url, &[])?
        });
        let opts = FetchOptions {
            user_agent: base.user_agent.clone(),
            timeout: self.deadline.saturating_duration_since(Instant::now()),
            max_bytes: self.bytes_left,
            allow_private: base.allow_private && same_origin,
            check_robots,
            allow_xml: true,
            redirect_home: self.home.clone(),
            headers: headers.clone(),
        };
        match fetch::fetch(url.as_str(), &opts).await {
            Ok(f) => {
                self.bytes_left = self.bytes_left.saturating_sub(f.consumed_bytes);
                let text = String::from_utf8_lossy(&f.body).into_owned();
                Ok((text, !headers.is_dropped()))
            }
            Err(e) => {
                self.bytes_left = self.bytes_left.saturating_sub(e.consumed);
                Err(e)
            }
        }
    }
}

/// `warn=auto-render-failed`と同じく、1行目に機械可読の印、2行目に理由とURLを出す。
fn warn_failed(url: &Url, e: &WebgrabError) {
    eprintln!("webgrab: warn=sitemap-failed");
    eprintln!("{}", sanitize_detail(&format!("{} url={url}", e.message)));
}

/// robots.txtの`Sitemap:`行の値を出現順に返す。
pub fn robots_sitemaps(robots: &str) -> impl Iterator<Item = &str> {
    robots.lines().filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        (key.trim().eq_ignore_ascii_case("sitemap") && !value.is_empty()).then_some(value)
    })
}

/// sitemapの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    UrlSet,
    Index,
}

/// sitemapの種類を最初の要素の名前で見る（`<s:sitemapindex>`のような接頭辞付きも同じ）。
pub fn kind(xml: &str) -> Kind {
    match root_name(xml).map(local_name) {
        Some("sitemapindex") => Kind::Index,
        _ => Kind::UrlSet,
    }
}

/// 最初の要素の名前。XML宣言・コメント・DOCTYPEは読み飛ばす。
fn root_name(xml: &str) -> Option<&str> {
    let mut rest = xml;
    loop {
        let tag = &rest[rest.find('<')?..];
        let skip = if tag.starts_with("<?") {
            tag.find("?>")? + 2
        } else if tag.starts_with("<!--") {
            tag.find("-->")? + 3
        } else if tag.starts_with("<!") {
            tag.find('>')? + 1
        } else {
            let name = &tag[1..];
            let end = name
                .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                .unwrap_or(name.len());
            return Some(&name[..end]);
        };
        rest = &tag[skip..];
    }
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

/// sitemapのXMLから`<loc>`の値を出現順に1件ずつ取り出す。XMLパーサーは使わず`<loc>`だけを
/// 前から1回走査する（巨大・深い入れ子の文書でも線形時間で終わり、全件を同時には持たない）。
/// 最初の要素が`<s:urlset>`のように接頭辞付きなら`<s:loc>`を読む。`<image:loc>`のような
/// 拡張の要素は別の接頭辞なので読まない。
pub fn locs(xml: &str) -> impl Iterator<Item = String> + '_ {
    let tag = match root_name(xml).and_then(|n| n.rsplit_once(':')) {
        Some((prefix, _)) => format!("{prefix}:loc"),
        None => "loc".to_string(),
    };
    let (open, close) = (format!("<{tag}"), format!("</{tag}"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        loop {
            let (value, after) = next_loc(rest, &open, &close)?;
            rest = after;
            if value.is_some() {
                return value;
            }
        }
    })
}

/// 次の`open`（`<loc`など）で始まる要素を探す。`(値, 残り)`を返し、値が空なら`None`を入れる。
/// 閉じタグ`close`が無ければ走査を終える。
fn next_loc<'a>(xml: &'a str, open: &str, close: &str) -> Option<(Option<String>, &'a str)> {
    let mut rest = xml;
    loop {
        let at = rest.find(open)?;
        let after_name = &rest[at + open.len()..];
        // `<location>`のような別名のタグを除く。
        if !after_name.starts_with(|c: char| c == '>' || c.is_ascii_whitespace()) {
            rest = after_name;
            continue;
        }
        let open_end = after_name.find('>')?;
        let body = &after_name[open_end + 1..];
        let end = body.find(close)?;
        return Some((loc_value(&body[..end]), &body[end..]));
    }
}

/// `<loc>`の中身をURL文字列にする。CDATAは中身をそのまま使い、それ以外は実体参照を戻す。
fn loc_value(raw: &str) -> Option<String> {
    let t = raw.trim();
    let v = match t
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        Some(cdata) => cdata.trim().to_string(),
        None => unescape(t),
    };
    (!v.is_empty()).then_some(v)
}

/// `;`を探す範囲（`&`と`;`を含む）。最長の参照`&#x10FFFF;`の長さ。区切らないと`&`だけが
/// 大量に並ぶ入力で`;`探しが末尾まで繰り返され、二乗時間になる。文字参照の先頭のゼロは
/// XMLで許されるので、その分だけ範囲を広げる（ゼロの並びは参照ごとに1回しか読まない）。
const MAX_REF_LEN: usize = 10;

/// XMLの定義済み実体参照5つと文字参照（`&#38;`、`&#x26;`）を前から1回で戻す。戻した文字は
/// 再び解釈しない（`&amp;lt;`は`&lt;`になる）。解釈できない参照はそのまま残す。
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let zeros = tail
            .strip_prefix("&#x")
            .or_else(|| tail.strip_prefix("&#"))
            .map_or(0, |d| d.bytes().take_while(|&b| b == b'0').count());
        let window = &tail.as_bytes()[..tail.len().min(MAX_REF_LEN + zeros)];
        let decoded = window
            .iter()
            .position(|&b| b == b';')
            .and_then(|end| Some((reference(&tail[1..end])?, end)));
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `&`と`;`の間の参照名を文字にする（XML 1.0 §4.1。16進は小文字の`x`だけ）。
fn reference(name: &str) -> Option<char> {
    let (digits, radix) = match name {
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "amp" => return Some('&'),
        _ => match name.strip_prefix("#x") {
            Some(hex) => (hex, 16),
            None => (name.strip_prefix('#')?, 10),
        },
    };
    // from_str_radixは先頭の`+`を受けるため、桁だけで出来ているかを先に見る。
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let c = char::from_u32(u32::from_str_radix(digits, radix).ok()?)?;
    (c != '\0').then_some(c)
}

/// `start`と同じホストのhttp/httpsのURLを、fragment除去・重複除去して受け取った順に並べる。
/// 候補は1件ずつ受け、条件に合うものだけを持つ。ポートも比べる。既定のポート（httpの80と
/// httpsの443）は`Url::port`が`None`にそろえるので、httpとhttpsが混ざったリンクは落とさない。
pub struct UrlList {
    host: Option<(String, Option<u16>)>,
    seen: HashSet<String>,
    out: String,
}

impl UrlList {
    pub fn new(start: &str) -> Self {
        let host = Url::parse(start)
            .ok()
            .and_then(|u| Some((u.host_str()?.to_string(), u.port())));
        Self {
            host,
            seen: HashSet::new(),
            out: String::new(),
        }
    }

    pub fn push(&mut self, candidate: &str) {
        let Some((host, port)) = &self.host else {
            return;
        };
        let Some(url) = crate::links::resolve(None, candidate) else {
            return;
        };
        let same = Url::parse(&url).is_ok_and(|u| u.host_str() == Some(host) && u.port() == *port);
        if !same || self.seen.contains(&url) {
            return;
        }
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out.push_str(&url);
        self.seen.insert(url);
    }

    /// 1行1件の一覧。
    pub fn finish(self) -> String {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_sitemaps_reads_every_sitemap_line_case_insensitively() {
        let txt = "User-agent: *\nDisallow: /a\nSitemap: https://x.test/s1.xml\nsitemap:https://x.test/s2.xml  \r\nSITEMAP : https://cdn.test/s3.xml\n";
        assert_eq!(
            robots_sitemaps(txt).collect::<Vec<_>>(),
            vec![
                "https://x.test/s1.xml",
                "https://x.test/s2.xml",
                "https://cdn.test/s3.xml"
            ]
        );
    }

    #[test]
    fn robots_sitemaps_ignores_empty_values_and_other_keys() {
        let txt =
            "Sitemap:\nSitemaps: https://x.test/no.xml\nDisallow: /sitemap.xml\nno colon line\n";
        assert_eq!(robots_sitemaps(txt).count(), 0);
    }

    fn parse(xml: &str) -> (Kind, Vec<String>) {
        (kind(xml), locs(xml).collect())
    }

    #[test]
    fn parse_urlset_returns_locs_in_order() {
        let xml = r#"<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
<url><loc>https://x.test/a</loc><lastmod>2026-01-01</lastmod></url>
<url><loc>
  https://x.test/b
</loc></url></urlset>"#;
        assert_eq!(
            parse(xml),
            (
                Kind::UrlSet,
                vec!["https://x.test/a".into(), "https://x.test/b".into()]
            )
        );
    }

    #[test]
    fn parse_detects_sitemap_index() {
        let xml =
            "<sitemapindex><sitemap><loc>https://x.test/s1.xml</loc></sitemap></sitemapindex>";
        assert_eq!(
            parse(xml),
            (Kind::Index, vec!["https://x.test/s1.xml".into()])
        );
    }

    #[test]
    fn kind_reads_the_root_element_not_any_mention() {
        let commented = "<?xml version=\"1.0\"?><!-- <sitemapindex> --><urlset></urlset>";
        assert_eq!(kind(commented), Kind::UrlSet);
        let cdata =
            "<urlset><url><loc><![CDATA[https://x.test/<sitemapindex>]]></loc></url></urlset>";
        assert_eq!(kind(cdata), Kind::UrlSet);
        let prefixed = "<s:sitemapindex xmlns:s=\"http://www.sitemaps.org/schemas/sitemap/0.9\">";
        assert_eq!(kind(prefixed), Kind::Index);
        let doctype = "<!DOCTYPE s [<!ENTITY a \"b\">]><sitemapindex></sitemapindex>";
        assert_eq!(kind(doctype), Kind::Index);
    }

    #[test]
    fn locs_follow_the_root_namespace_prefix_and_skip_extensions() {
        let prefixed = "<s:urlset xmlns:s=\"http://www.sitemaps.org/schemas/sitemap/0.9\"><s:url><s:loc>https://x.test/a</s:loc><image:loc>https://x.test/i.png</image:loc></s:url></s:urlset>";
        assert_eq!(parse(prefixed).1, vec!["https://x.test/a".to_string()]);
        let plain = "<urlset><url><loc>https://x.test/b</loc><image:image><image:loc>https://x.test/i.png</image:loc></image:image></url></urlset>";
        assert_eq!(parse(plain).1, vec!["https://x.test/b".to_string()]);
    }

    #[test]
    fn unescape_accepts_leading_zeros_in_character_references() {
        assert_eq!(unescape("a=1&#00000000038;b=2"), "a=1&b=2");
        assert_eq!(unescape("&#x0000000041;"), "A");
        assert_eq!(unescape("&#0000000000;"), "&#0000000000;");
    }

    #[test]
    fn url_list_treats_a_different_port_as_another_host() {
        let got = same_host_list(
            "https://x.test:8443/",
            &[
                "https://x.test/a",
                "https://x.test:8443/b",
                "http://x.test:8443/c",
            ],
        );
        assert_eq!(got, "https://x.test:8443/b\nhttp://x.test:8443/c");
    }

    #[test]
    fn unescape_reads_references_up_to_the_longest_code_point_only() {
        assert_eq!(unescape("&#x10FFFF;"), "\u{10FFFF}");
        assert_eq!(unescape("&#x110000;&#x010FFFF;"), "&#x110000;\u{10FFFF}");
        assert_eq!(unescape("&&;&#;&#x;&#+1;&amp"), "&&;&#;&#x;&#+1;&amp");
    }

    #[test]
    fn parse_unescapes_the_five_xml_entities() {
        let xml =
            "<urlset><url><loc>https://x.test/?a=1&amp;b=&lt;&gt;&quot;&apos;</loc></url></urlset>";
        assert_eq!(
            parse(xml).1,
            vec!["https://x.test/?a=1&b=<>\"'".to_string()]
        );
    }

    #[test]
    fn parse_unescapes_numeric_character_references() {
        let xml = "<urlset><loc>https://x.test/?a=1&#38;b=2&#x26;c=&#X3C;&#0;&#xZZ;&#99999999;</loc></urlset>";
        assert_eq!(
            parse(xml).1,
            vec!["https://x.test/?a=1&b=2&c=&#X3C;&#0;&#xZZ;&#99999999;".to_string()]
        );
    }

    #[test]
    fn parse_unwraps_cdata_without_unescaping_it() {
        let xml = "<urlset><url><loc><![CDATA[https://x.test/?a=1&amp;b]]></loc></url></urlset>";
        assert_eq!(parse(xml).1, vec!["https://x.test/?a=1&amp;b".to_string()]);
    }

    #[test]
    fn parse_skips_tags_that_only_start_with_loc() {
        let xml = "<urlset><url><location>https://x.test/no</location><loc a=\"1\">https://x.test/yes</loc></url></urlset>";
        assert_eq!(parse(xml).1, vec!["https://x.test/yes".to_string()]);
    }

    #[test]
    fn parse_drops_unterminated_and_empty_locs() {
        assert!(parse("<urlset><loc></loc><loc>  </loc>").1.is_empty());
        assert!(parse("<urlset><loc>https://x.test/cut").1.is_empty());
        assert!(parse("<urlset><loc").1.is_empty());
    }

    fn same_host_list(start: &str, candidates: &[&str]) -> String {
        let mut list = UrlList::new(start);
        for c in candidates {
            list.push(c);
        }
        list.finish()
    }

    #[test]
    fn url_list_keeps_same_host_http_urls_deduplicated_in_order() {
        let got = same_host_list(
            "https://x.test/start",
            &[
                "https://x.test/b#frag",
                "http://x.test/a",
                "https://x.test/b",
                "https://other.test/c",
                "https://sub.x.test/d",
                "mailto:a@x.test",
                "relative/path",
            ],
        );
        assert_eq!(got, "https://x.test/b\nhttp://x.test/a");
    }

    #[test]
    fn url_list_is_empty_for_unparsable_start() {
        assert_eq!(same_host_list("not a url", &["https://x.test/a"]), "");
    }

    #[test]
    fn classify_reads_only_absolute_locs() {
        let mut list = UrlList::new("https://x.test/");
        let idx = "<sitemapindex><sitemap><loc>c1.xml</loc></sitemap><sitemap><loc>https://x.test/maps/c2.xml</loc></sitemap></sitemapindex>";
        assert_eq!(
            classify(idx, &mut list, &Cell::new(0)).collect::<Vec<_>>(),
            vec![Url::parse("https://x.test/maps/c2.xml").unwrap()]
        );
        let set =
            "<urlset><loc>/p</loc><loc>https://y.test/q</loc><loc>https://x.test/r</loc></urlset>";
        assert_eq!(classify(set, &mut list, &Cell::new(0)).count(), 0);
        assert_eq!(list.finish(), "https://x.test/r");
    }

    #[test]
    fn pending_holds_up_to_the_limit_and_counts_the_rest() {
        let u = |p: &str| Url::parse(&format!("https://x.test/{p}")).unwrap();
        let mut pending = Pending::default();
        pending.offer(u("a.xml.GZ"), false, true, 0);
        assert_eq!((pending.remaining(), pending.gzip), (0, 1));
        for i in 0..MAX_SITEMAPS {
            pending.offer(u(&format!("{i}.xml")), true, false, 1);
        }
        assert_eq!(pending.queue.len(), MAX_SITEMAPS - 1);
        assert_eq!(pending.dropped, 1);
        assert_eq!(pending.remaining(), MAX_SITEMAPS);
        assert_eq!(pending.queue.front(), Some(&(u("0.xml"), true, false)));
    }

    #[test]
    fn stop_reason_checks_bytes_then_deadline() {
        let later = Instant::now() + std::time::Duration::from_secs(60);
        let b = |bytes_left, deadline| Budget {
            deadline,
            bytes_left,
            home: None,
        };
        assert_eq!(b(1, later).stop_reason(), None);
        assert_eq!(b(0, later).stop_reason(), Some("max-bytes"));
        let past = Instant::now();
        assert_eq!(b(0, past).stop_reason(), Some("max-bytes"));
        assert_eq!(b(1, past).stop_reason(), Some("timeout"));
    }
}
