//! render経路のE2E（設計 08 §6）。実Chromeとローカルサーバで検証する。WEBGRAB_E2E=1で有効。
mod common;
use common::*;

macro_rules! e2e {
    ($name:ident, $body:block) => {
        #[test]
        fn $name() {
            if !e2e_enabled() {
                return;
            }
            let _g = E2E_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            $body
        }
    };
}

fn all_routes() -> Vec<Route> {
    let mut v = vec![
        csr_fast(),
        csr_slow(),
        static_article(),
        short_static(),
        big_gzip(),
        dom_bomb(),
        redirect_old(),
        dir_page(),
        replace_page(),
        push_page(),
        short_push(),
    ];
    v.extend(csr_xhr());
    v
}

e2e!(e1_render_csr_fast, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_fast"),
        "--render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_FAST), "{out}");
});

e2e!(e2_render_csr_slow_waits_past_old_fixed_sleep, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_slow"),
        "--render",
        "--allow-private",
        "--no-robots",
        "--wait-ms",
        "8000",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_SLOW), "{out}");
});

e2e!(e3_render_xhr, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_xhr"),
        "--render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_XHR), "{out}");
});

e2e!(e4_auto_render_escalates_on_empty_shell, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_fast"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_FAST), "{out}");
    assert!(err.contains("info=auto-render reason=empty"), "{err}");
    assert!(!out.contains("short-content"), "{out}");
});

e2e!(e5_auto_render_does_not_launch_for_static_article, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/static"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_STATIC));
    assert!(!err.contains("auto-render"), "{err}");
});

e2e!(e6_json_continue_command_uses_render, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_fast"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
        "--max-chars",
        "50",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "rendered");
    let cc = v["continue_command"].as_str().unwrap();
    assert!(
        cc.contains("--render") && !cc.contains("--auto-render"),
        "{cc}"
    );
});

e2e!(e7_wait_cap_is_enforced, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_slow"),
        "--render",
        "--allow-private",
        "--no-robots",
        "--wait-ms",
        "1500",
    ]);
    assert!(!out.contains(SENTINEL_SLOW), "{out}");
    let ok = (code == 0 && out.contains("[webgrab:short-content"))
        || (code == 6 && err.contains("error=empty"));
    assert!(ok, "code={code} out={out} err={err}");
});

e2e!(e8_auto_render_falls_back_when_chrome_missing, {
    let s = start(all_routes());
    let (code, _out, err) = webgrab_raw(&[
        &s.url("/csr_fast"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--chrome-path",
        "/nonexistent/chrome",
    ]);
    assert_eq!(code, 6, "{err}");
    assert!(
        err.lines()
            .any(|l| l.starts_with("webgrab: error=empty hint=--raw")),
        "{err}"
    );
    assert!(
        err.lines()
            .any(|l| l.starts_with("webgrab: warn=auto-render-failed reason=render")),
        "{err}"
    );
});

e2e!(e9_render_refuses_internal_without_allow_private, {
    let s = start(all_routes());
    let (code, _out, err) = webgrab(&[&s.url("/csr_fast"), "--render", "--no-robots"]);
    assert_eq!(code, 8, "{err}");
    assert!(err.contains("error=netguard"), "{err}");
});

e2e!(e10a_no_gain_keeps_static_result, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/short"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_SHORT), "{out}");
    assert!(
        out.contains("[webgrab:render-status no-gain reason=shorter]"),
        "{out}"
    );
    assert!(
        err.contains("warn=auto-render-no-gain reason=shorter"),
        "{err}"
    );
});

e2e!(e10b_no_gain_json_char_counts, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/short"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "no-gain");
    assert!(
        v["rendered_chars"].as_u64().unwrap() < v["static_chars"].as_u64().unwrap(),
        "{out}"
    );
});

e2e!(e11_max_chars_zero_still_escalates, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_fast"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
        "--max-chars",
        "0",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "rendered");
    assert_eq!(v["markdown"], "");
});

e2e!(e12_raw_escalates_on_visible_text, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_fast"),
        "--auto-render",
        "--raw",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "rendered");
    assert!(v["markdown"].as_str().unwrap().contains(SENTINEL_FAST));
});

e2e!(e13_render_max_bytes_counts_decoded_bytes, {
    let s = start(all_routes());
    let (code, _out, err) = webgrab(&[
        &s.url("/big_gzip"),
        "--render",
        "--allow-private",
        "--no-robots",
        "--max-bytes",
        "1048576",
    ]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("error=http"), "{err}");
});

e2e!(e14_static_phase_error_propagates_under_auto_render, {
    let s = start(all_routes());
    let (code, _out, err) = webgrab(&[
        &s.url("/big_gzip"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--max-bytes",
        "1048576",
    ]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("error=http"), "{err}");
});

e2e!(e15_dom_bomb_is_capped_before_content, {
    let s = start(all_routes());
    let (code, _out, err) = webgrab(&[
        &s.url("/dom_bomb"),
        "--render",
        "--allow-private",
        "--no-robots",
        "--max-bytes",
        "1048576",
    ]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("error=http"), "{err}");
});

e2e!(e16_no_sandbox_warns_when_chrome_launches, {
    // 項目14の肯定側。Chromeを起動する実行では警告を1行出す。
    // webgrab_rawで環境変数由来の`--no-sandbox`重複を避け、フラグは明示指定だけにする。
    let s = start(all_routes());
    let mut args = vec![
        s.url("/static"),
        "--render".to_string(),
        "--no-sandbox".to_string(),
        "--allow-private".to_string(),
        "--no-robots".to_string(),
    ];
    if let Ok(p) = std::env::var("WEBGRAB_CHROME") {
        args.push("--chrome-path".to_string());
        args.push(p);
    }
    let argv: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (code, out, err) = webgrab_raw(&argv);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_STATIC), "{out}");
    assert_eq!(
        err.lines()
            .filter(|l| *l == "webgrab: warn=no-sandbox")
            .count(),
        1,
        "{err}"
    );
});

// 設計10 §6のE16〜E20（render後URLの採用）。既存の`e16_no_sandbox_...`は設計08の項目であり、
// 番号は設計書ごとに独立している。
e2e!(e16_redirect_target_becomes_base_url, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[&s.url("/old"), "--render", "--allow-private", "--no-robots"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!("URL Source: {}", s.url("/dir/page"))),
        "{out}"
    );
    assert!(out.contains(&s.url("/dir/next.html")), "{out}");
});

e2e!(e17_location_replace_updates_url_and_continue_command, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/replace"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
        "--max-chars",
        "50",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "rendered", "{out}");
    assert_eq!(v["url"], s.url("/dir/page"), "{out}");
    let cc = v["continue_command"].as_str().unwrap();
    assert!(cc.contains(&s.url("/dir/page")), "{cc}");
});

e2e!(e18_pushstate_changes_path_within_same_origin, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/push"),
        "--render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_PUSH), "{out}");
    assert!(
        out.contains(&format!("URL Source: {}", s.url("/dir/pushed"))),
        "{out}"
    );
});

e2e!(e19_cross_origin_replace_adopts_landing_port, {
    let b = start(vec![dir_page()]);
    let a = start(vec![cross_replace(&b.url("/dir/page"))]);
    let (code, out, err) = webgrab(&[
        &a.url("/cross"),
        "--render",
        "--allow-private",
        "--no-robots",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_DIR), "{out}");
    assert!(
        out.contains(&format!("URL Source: {}", b.url("/dir/page"))),
        "{out}"
    );
});

e2e!(e20_no_gain_keeps_static_url, {
    let s = start(all_routes());
    let (code, out, err) = webgrab(&[
        &s.url("/short_push"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "--format",
        "json",
    ]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["render_status"], "no-gain", "{out}");
    assert_eq!(v["url"], s.url("/short_push"), "{out}");
});

const AUTH: &str = "Authorization: Bearer s3cr3t-token";
const AUTH_SENT: &str = "authorization: bearer s3cr3t-token";

e2e!(e21_header_reaches_page_and_same_origin_xhr_only, {
    let other = start(vec![Route::html("/pixel", "")]);
    let mut routes = csr_xhr();
    routes[0].headers = vec![("Set-Cookie", "sid=page-cookie; Path=/".to_string())];
    let img = format!("<img src=\"{}\">", other.url("/pixel"));
    routes[0].body.extend_from_slice(img.as_bytes());
    let s = start(routes);
    let (code, out, err) = webgrab(&[
        &s.url("/csr_xhr"),
        "--render",
        "--allow-private",
        "-H",
        AUTH,
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_XHR), "{out}");
    let page = &s.requests_to("/csr_xhr")[0];
    assert!(page.contains(AUTH_SENT), "{page}");
    // CDPのheadersは全置換なので、Chrome本来のヘッダが残ることも確かめる
    assert!(page.contains("user-agent: mozilla"), "{page}");
    assert!(page.contains("accept: text/html"), "{page}");
    let api = &s.requests_to("/api/data")[0];
    assert!(api.contains(AUTH_SENT), "{api}");
    assert!(api.contains("sid=page-cookie"), "{api}");
    assert!(api.contains("referer: "), "{api}");
    let pixel = other.requests_to("/pixel");
    assert_eq!(pixel.len(), 1);
    assert!(!pixel[0].contains("s3cr3t"), "{pixel:?}");
    assert!(!s.requests_to("/robots.txt")[0].contains("s3cr3t"));
    assert!(!err.contains("header-dropped"), "{err}");
});

e2e!(
    e22_render_cross_origin_redirect_never_leaks_or_lends_header,
    {
        // 転送先のページが元オリジンへ要求を出しても、認証ヘッダを貸さない
        // 元オリジンのポートはURLフラグメントで転送先へ渡す（サーバの起動順が循環するため）
        let other = start(vec![Route::html(
            "/landing",
            "<p>landing</p><script>fetch('http://127.0.0.1:'+location.hash.slice(1)+'/action',{mode:'no-cors'})</script>",
        )]);
        let s = start_with(|port| {
            vec![
                redirect("/old", other.url(&format!("/landing#{port}"))),
                Route::html("/action", ""),
            ]
        });
        for flag in ["--render", "--auto-render"] {
            let (code, _out, err) = webgrab(&[
                &s.url("/old"),
                flag,
                "--raw",
                "--allow-private",
                "--no-robots",
                "-H",
                AUTH,
            ]);
            assert_eq!(code, 0, "{err}");
            assert_eq!(err.matches("warn=header-dropped").count(), 1, "{err}");
        }
        assert!(s.requests_to("/old").iter().all(|r| r.contains(AUTH_SENT)));
        // --renderで1回、--auto-renderで静的取得とrenderの2回
        let landed = other.requests_to("/landing");
        assert_eq!(landed.len(), 3);
        assert!(landed.iter().all(|r| !r.contains("s3cr3t")), "{landed:?}");
        let action = s.requests_to("/action");
        assert_eq!(action.len(), 2);
        assert!(action.iter().all(|r| !r.contains("s3cr3t")), "{action:?}");
    }
);

e2e!(e23_render_same_origin_redirect_keeps_header, {
    let s = start(vec![redirect("/old", "/static".into()), static_article()]);
    let (code, out, err) = webgrab(&[
        &s.url("/old"),
        "--render",
        "--allow-private",
        "--no-robots",
        "-H",
        AUTH,
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_STATIC), "{out}");
    assert!(s.requests_to("/static")[0].contains(AUTH_SENT));
});

e2e!(e24_auto_render_escalation_keeps_header, {
    let s = start(csr_xhr());
    let (code, out, err) = webgrab(&[
        &s.url("/csr_xhr"),
        "--auto-render",
        "--allow-private",
        "--no-robots",
        "-H",
        AUTH,
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(SENTINEL_XHR), "{out}");
    let page = s.requests_to("/csr_xhr");
    assert_eq!(page.len(), 2, "静的取得とrenderの2回");
    assert!(page.iter().all(|r| r.contains(AUTH_SENT)), "{page:?}");
    assert!(s.requests_to("/api/data")[0].contains(AUTH_SENT));
});

e2e!(
    e25_render_header_stays_dropped_when_other_origin_navigates_back,
    {
        let other = start(vec![Route::html(
            "/landing",
            "<script>location.href='http://127.0.0.1:'+location.hash.slice(1)+'/static'</script>",
        )]);
        let s = start_with(|port| {
            vec![
                redirect("/old", other.url(&format!("/landing#{port}"))),
                static_article(),
            ]
        });
        let (code, out, err) = webgrab(&[
            &s.url("/old"),
            "--render",
            "--allow-private",
            "--no-robots",
            "-H",
            AUTH,
        ]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains(SENTINEL_STATIC), "{out}");
        let back = s.requests_to("/static");
        assert!(!back.is_empty());
        assert!(back.iter().all(|r| !r.contains("s3cr3t")), "{back:?}");
    }
);

e2e!(
    e26_render_header_is_not_lent_to_requests_chosen_by_other_origin,
    {
        // 別ポートは同一サイトなので、iframeも画像の転送も親と同じFetch interceptionに現れる
        let other = start(vec![Route::html(
            "/frame",
            "<script>fetch('http://127.0.0.1:'+location.hash.slice(1)+'/from-frame',{mode:'no-cors',method:'POST'})</script>",
        )]);
        let mut hop = None;
        let s = start_with(|port| {
            let hop = hop.insert(start(vec![redirect(
                "/hop",
                format!("http://127.0.0.1:{port}/from-hop"),
            )]));
            vec![
                Route::html(
                    "/page",
                    format!(
                        "<p>page</p><iframe src=\"{}\"></iframe><img src=\"{}\"><script>fetch('/moved')</script>",
                        other.url(&format!("/frame#{port}")),
                        hop.url("/hop"),
                    ),
                ),
                Route::html("/from-frame", ""),
                Route::html("/from-hop", ""),
                redirect("/moved", "/moved-to".into()),
                Route::html("/moved-to", ""),
            ]
        });
        let (code, _out, err) = webgrab(&[
            &s.url("/page"),
            "--render",
            "--raw",
            "--allow-private",
            "--no-robots",
            "-H",
            AUTH,
        ]);
        assert_eq!(code, 0, "{err}");
        assert!(s.requests_to("/page")[0].contains(AUTH_SENT));
        // 同一オリジン内で完結する転送では認証を保つ
        assert!(s.requests_to("/moved-to")[0].contains(AUTH_SENT));
        for path in ["/from-frame", "/from-hop"] {
            let got = s.requests_to(path);
            assert_eq!(got.len(), 1, "{path}");
            assert!(!got[0].contains("s3cr3t"), "{path}: {got:?}");
        }
    }
);

e2e!(
    e27_render_header_is_not_lent_to_navigation_started_by_iframe,
    {
        for script in [
            "top.location.href=u",
            "var f=document.createElement('form');f.method='post';f.target='_top';f.action=u;document.body.append(f);f.submit()",
        ] {
            let other = start(vec![Route::html(
                "/frame",
                format!(
                    "<body><script>var u='http://127.0.0.1:'+location.hash.slice(1)+'/action';{script}</script></body>"
                ),
            )]);
            let s = start_with(|port| {
                vec![
                    Route::html(
                        "/page",
                        format!(
                            "<p>page</p><iframe src=\"{}\"></iframe>",
                            other.url(&format!("/frame#{port}"))
                        ),
                    ),
                    Route::html("/action", "<p>action</p>"),
                ]
            });
            let (code, _out, err) = webgrab(&[
                &s.url("/page"),
                "--render",
                "--raw",
                "--allow-private",
                "--no-robots",
                "-H",
                AUTH,
            ]);
            assert_eq!(code, 0, "{err}");
            assert!(s.requests_to("/page")[0].contains(AUTH_SENT));
            let action = s.requests_to("/action");
            assert_eq!(action.len(), 1, "{script}");
            assert!(!action[0].contains("s3cr3t"), "{script}: {action:?}");
            assert!(
                err.contains("warn=header-dropped reason=page-navigation"),
                "{err}"
            );
        }
    }
);

/// `page`を認証付きで描画し、終了コード0を確かめる
fn render_with_auth(url: &str) {
    let (code, _out, err) = webgrab(&[
        url,
        "--render",
        "--raw",
        "--allow-private",
        "--no-robots",
        "-H",
        AUTH,
    ]);
    assert_eq!(code, 0, "{err}");
}

e2e!(
    e28_render_header_is_not_lent_to_document_planted_by_popup,
    {
        // ポップアップはopener.locationで、最上位ページを自分のオリジンのblob文書へ差し替えられる
        let other = start(vec![Route::html(
            "/popup",
            "<script>var u='http://127.0.0.1:'+location.hash.slice(1)+'/action';\
         opener.location=URL.createObjectURL(new Blob(['<script>fetch(\"'+u+'\",{mode:\"no-cors\"})</scr'+'ipt>'],{type:'text/html'}))</script>",
        )]);
        let s = start_with(|port| {
            vec![
                Route::html(
                    "/page",
                    format!(
                        "<p>page</p><script>window.open('{}')</script>",
                        other.url(&format!("/popup#{port}"))
                    ),
                ),
                Route::html("/action", ""),
            ]
        });
        render_with_auth(&s.url("/page"));
        assert!(s.requests_to("/page")[0].contains(AUTH_SENT));
        let action = s.requests_to("/action");
        assert_eq!(action.len(), 1, "差し替えが成立していない");
        assert!(action.iter().all(|r| !r.contains("s3cr3t")), "{action:?}");
    }
);

e2e!(e29_render_header_is_not_lent_to_urls_in_other_origin_css, {
    let mut other = None;
    let s = start_with(|port| {
        let css = other.insert(start(vec![Route {
            content_type: "text/css",
            ..Route::html(
                "/x.css",
                format!("body{{background:url(http://127.0.0.1:{port}/from-css)}}"),
            )
        }]));
        vec![
            Route::html(
                "/page",
                format!(
                    "<link rel=stylesheet href=\"{}\"><p>page</p><img src=\"/own.png\">",
                    css.url("/x.css")
                ),
            ),
            Route::html("/from-css", ""),
            // Refererを送らないページ自身の要求には付け続ける
            Route {
                headers: vec![("Referrer-Policy", "no-referrer".to_string())],
                ..Route::html("/quiet", "<p>quiet</p><script>fetch('/api')</script>")
            },
            Route::html("/own.png", ""),
            Route::html("/api", ""),
        ]
    });
    render_with_auth(&s.url("/page"));
    assert!(s.requests_to("/own.png")[0].contains(AUTH_SENT));
    let got = s.requests_to("/from-css");
    assert_eq!(got.len(), 1);
    assert!(!got[0].contains("s3cr3t"), "{got:?}");
    render_with_auth(&s.url("/quiet"));
    assert!(s.requests_to("/api")[0].contains(AUTH_SENT));
});

e2e!(
    e30_render_authenticated_response_is_not_served_from_cache_to_iframe,
    {
        let other = start(vec![Route::html(
            "/frame",
            "<script>fetch('http://127.0.0.1:'+location.hash.slice(1)+'/data')</script>",
        )]);
        let s = start_with(|port| {
            vec![
                Route::html(
                    "/page",
                    format!(
                        "<p>page</p><script>fetch('/data').then(r=>r.text()).then(()=>{{var f=document.createElement('iframe');f.src='{}';document.body.append(f)}})</script>",
                        other.url(&format!("/frame#{port}"))
                    ),
                ),
                Route {
                    headers: vec![
                        ("Cache-Control", "max-age=600".to_string()),
                        ("Access-Control-Allow-Origin", "*".to_string()),
                    ],
                    ..Route::html("/data", "private")
                },
            ]
        });
        render_with_auth(&s.url("/page"));
        let data = s.requests_to("/data");
        assert_eq!(data.len(), 2, "iframeの要求がキャッシュで満たされている");
        assert!(data[0].contains(AUTH_SENT));
        assert!(!data[1].contains("s3cr3t"), "{data:?}");
    }
);

e2e!(
    e31_render_header_is_not_lent_to_document_planted_by_sandboxed_iframe,
    {
        let other = start(vec![Route::html(
            "/frame",
            "<script>var u='http://127.0.0.1:'+location.hash.slice(1)+'/action';\
         top.location=URL.createObjectURL(new Blob(['<script>fetch(\"'+u+'\",{mode:\"no-cors\",method:\"POST\"})</scr'+'ipt>'],{type:'text/html'}))</script>",
        )]);
        let s = start_with(|port| {
            vec![
                Route::html(
                    "/page",
                    format!(
                        "<p>page</p><iframe sandbox=\"allow-scripts allow-top-navigation\" src=\"{}\"></iframe>",
                        other.url(&format!("/frame#{port}"))
                    ),
                ),
                Route::html("/action", ""),
            ]
        });
        render_with_auth(&s.url("/page"));
        assert!(s.requests_to("/page")[0].contains(AUTH_SENT));
        let action = s.requests_to("/action");
        assert_eq!(action.len(), 1, "差し替えが成立していない");
        assert!(!action[0].contains("s3cr3t"), "{action:?}");
    }
);
