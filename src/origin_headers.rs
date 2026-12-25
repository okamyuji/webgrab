//! `--header`で渡された利用者ヘッダー。指定URLと同一オリジンの要求にだけ付ける（設計§3.2）
//! 認証情報を運ぶため、エラー文にヘッダー値を含めない

use crate::error::{ExitCode, Result, WebgrabError};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::sync::atomic::{AtomicBool, Ordering};
use url::{Origin, Url};

/// 接続・メッセージ長・展開を壊すため指定を拒否するヘッダー（`proxy-*`は別途拒否）
const FORBIDDEN: [&str; 10] = [
    "host",
    "content-length",
    "transfer-encoding",
    "accept-encoding",
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "expect",
];

pub struct OriginHeaders {
    origin: Origin,
    headers: HeaderMap,
    dropped: AtomicBool,
}

impl OriginHeaders {
    /// `Name: Value`形式の指定を検証する。オリジンは利用者が指定したURLから取る
    pub fn parse(url: &Url, specs: &[String]) -> Result<Self> {
        let mut headers = HeaderMap::new();
        for spec in specs {
            let usage = |m: String| WebgrabError::new(ExitCode::Usage, m);
            let (name, value) = spec
                .split_once(':')
                .ok_or_else(|| usage("invalid --header (expected 'Name: Value')".into()))?;
            let name = HeaderName::from_bytes(name.trim().as_bytes())
                .map_err(|_| usage("invalid --header name".into()))?;
            if FORBIDDEN.contains(&name.as_str()) || name.as_str().starts_with("proxy-") {
                return Err(usage(format!("--header {name} is not allowed")));
            }
            let mut value = HeaderValue::from_str(value.trim_matches([' ', '\t']))
                .ok()
                .filter(|v| !v.is_empty() && v.to_str().is_ok())
                .ok_or_else(|| usage(format!("invalid or empty --header value for {name}")))?;
            value.set_sensitive(true);
            if headers.insert(&name, value).is_some() {
                return Err(usage(format!("duplicate --header {name}")));
            }
        }
        Ok(Self {
            origin: url.origin(),
            headers,
            dropped: AtomicBool::new(false),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    /// 別の転送の連鎖に使う複製、ここまでに外していれば外したまま引き継ぐ
    pub fn fork(&self) -> Self {
        Self {
            origin: self.origin.clone(),
            headers: self.headers.clone(),
            dropped: AtomicBool::new(self.is_dropped()),
        }
    }

    /// `for_main`に渡したURLが一度でも対象オリジンを離れたか
    pub fn is_dropped(&self) -> bool {
        self.dropped.load(Ordering::SeqCst)
    }

    /// `url`へ送ってよいヘッダー、指定なし・別オリジン・`for_main`で外した後は`None`
    pub fn for_url(&self, url: &Url) -> Option<&HeaderMap> {
        (!self.headers.is_empty() && !self.is_dropped() && url.origin() == self.origin)
            .then_some(&self.headers)
    }

    /// ページ本体の取得先に対する`for_url`
    /// 別オリジンへ出たら以後は元のオリジンへ戻っても付けない
    /// 途中のサイトが選んだ要求に認証情報を貸さないため
    pub fn for_main(&self, url: &Url) -> Option<&HeaderMap> {
        if url.origin() != self.origin {
            self.drop_for("cross-origin", url);
        }
        self.for_url(url)
    }

    /// 以後どの要求にも付けない、最初の1回だけ理由と遷移先を通知する
    pub fn drop_for(&self, reason: &str, url: &Url) {
        if !self.dropped.swap(true, Ordering::SeqCst) && !self.headers.is_empty() {
            eprintln!(
                "webgrab: warn=header-dropped reason={reason} origin={}",
                url.origin().ascii_serialization()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_requires_same_scheme_host_and_port() {
        let u = |s: &str| Url::parse(s).unwrap();
        let h = OriginHeaders::parse(&u("https://a.test/x"), &["X-Api-Key: k".into()]).unwrap();
        assert!(h.for_url(&u("https://a.test:443/other")).is_some());
        for other in [
            "http://a.test/x",
            "https://a.test:8443/x",
            "https://sub.a.test/x",
            "https://a.test.evil.test/x",
            "https://a.test@evil.test/x",
        ] {
            assert!(h.for_url(&u(other)).is_none(), "{other}");
        }
    }
}
