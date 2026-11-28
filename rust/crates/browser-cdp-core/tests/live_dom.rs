//! Live-drive tests: a real Chromium, a `data:` page, and DOM polling.
//!
//! These are the proof that the CDP driver works, not a mock. They are skipped
//! (not failed) when no browser binary is present, because the module's own
//! contract is "browser or an explicit error" — a CI box without Chromium must
//! report the host problem, not a green check.
//!
//! They are **also** skipped when `FIVEROUTER_BROWSER=off` (or the upstream
//! `NINEROUTER_BROWSER=off`). Launching a real
//! browser from a test suite is not something a developer's laptop should have
//! to do just because they ran `cargo test`; every other Chromium lane in this
//! workspace honours the same switch.

use std::time::Duration;

use browser_cdp_core::{parse_cookie_header, Browser, LaunchOptions};
use serde_json::json;

/// Serializes the tests: four concurrent Chromium launches exhaust the host's
/// process budget and the profile dirs race.
async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static M: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

fn browser_available() -> bool {
    browser_cdp_core::browsers_enabled() && browser_cdp_core::locate_browser().is_some()
}

/// A loopback origin serving one HTML document, so the page is a real
/// `http://` document rather than an opaque `data:` one.
async fn page_with_html(html: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().fallback(axum::routing::any(move || async move {
        (
            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            html,
        )
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/"), handle)
}

#[tokio::test]
async fn the_driver_navigates_and_evaluates_dom() {
    let _serial = serial().await;
    if !browser_available() {
        eprintln!("skipping: no Chromium on this host, or FIVEROUTER_BROWSER=off");
        return;
    }
    let browser = Browser::launch(LaunchOptions::default())
        .await
        .expect("browser should launch");
    let page = browser.page().clone();

    // A page with a textarea and a button, like every web executor's chat form.
    // A real loopback origin: `data:` pages have an opaque origin and
    // `document.readyState` behaviour that differs from a fetched document.
    let (base, _server) = page_with_html(
        "<html><body><textarea id='i'></textarea>\
                <button id='b' onclick=\"document.title='sent'\">Send</button>\
                <div id='out'>ready</div></body></html>",
    )
    .await;
    page.goto(&base, Duration::from_secs(20))
        .await
        .expect("navigation");

    // Read state exactly the way the DOM modules do.
    let out = page
        .evaluate(
            "document.querySelector('#out').textContent",
            Duration::from_secs(10),
        )
        .await
        .expect("evaluate");
    assert_eq!(out, json!("ready"));

    // Type into the input and click, then observe the page's own reaction.
    page.evaluate(
        "(() => { const i = document.querySelector('#i'); \
          i.value = 'hello'; i.dispatchEvent(new Event('input', {bubbles: true})); return i.value; })()",
        Duration::from_secs(10),
    )
    .await
    .expect("fill");
    page.evaluate(
        "document.querySelector('#b').click()",
        Duration::from_secs(10),
    )
    .await
    .expect("click");

    let title = page
        .evaluate("document.title", Duration::from_secs(10))
        .await
        .expect("title");
    assert_eq!(title, json!("sent"));
    browser.shutdown().await;
}

#[tokio::test]
async fn a_seeded_cookie_reaches_the_page() {
    let _serial = serial().await;
    if !browser_available() {
        eprintln!("skipping: no Chromium on this host, or FIVEROUTER_BROWSER=off");
        return;
    }
    let browser = Browser::launch(LaunchOptions::default())
        .await
        .expect("browser should launch");
    let page = browser.page().clone();

    let pairs = parse_cookie_header("hatch_sess=abc123; other=1");
    assert_eq!(pairs.len(), 2);

    // A `data:` page cannot hold cookies, so this asserts the CDP call itself
    // succeeds for a real origin (the value is read back by the cookie jar).
    page.goto("https://example.com/", Duration::from_secs(30))
        .await
        .expect("navigation");
    let cookie = browser_cdp_core::Cookie::for_origin("https://example.com", "hatch_sess", "abc");
    page.set_cookie(&cookie).await.expect("cookie set");
    let read_back = page
        .evaluate("document.cookie", Duration::from_secs(10))
        .await
        .expect("read cookies");
    // `httpOnly` is false for this cookie, so the page can see it.
    assert!(
        read_back.as_str().unwrap_or("").contains("hatch_sess=abc"),
        "{read_back}"
    );
    browser.shutdown().await;
}

#[tokio::test]
async fn polling_sees_a_reply_appear_after_the_click() {
    let _serial = serial().await;
    if !browser_available() {
        eprintln!("skipping: no Chromium on this host, or FIVEROUTER_BROWSER=off");
        return;
    }
    let browser = Browser::launch(LaunchOptions::default())
        .await
        .expect("browser should launch");
    let page = browser.page().clone();
    let (base, _server) = page_with_html(
        "<html><body><div id='bubbles'></div>\
                <script>setTimeout(() => { const d=document.createElement('div'); \
                d.className='bubble'; d.textContent='streamed reply'; \
                document.getElementById('bubbles').appendChild(d); }, 300);</script>\
                </body></html>",
    )
    .await;
    page.goto(&base, Duration::from_secs(20))
        .await
        .expect("navigation");

    // The executor pattern: poll until the reply's text stops changing.
    let probe = "(() => { const b = [...document.querySelectorAll('.bubble')]; \
                 return b.length ? b[b.length - 1].textContent : ''; })()";
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut last = String::new();
    loop {
        let value = page
            .evaluate(probe, Duration::from_secs(5))
            .await
            .unwrap_or(json!(""));
        if let Some(text) = value.as_str() {
            if text != last {
                last = text.to_string();
            }
            if last == "streamed reply" {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reply never appeared (last={last:?})"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(last, "streamed reply");
    browser.shutdown().await;
}

#[tokio::test]
async fn a_script_exception_surfaces_as_an_error() {
    let _serial = serial().await;
    if !browser_available() {
        eprintln!("skipping: no Chromium on this host, or FIVEROUTER_BROWSER=off");
        return;
    }
    let browser = Browser::launch(LaunchOptions::default())
        .await
        .expect("browser should launch");
    let page = browser.page().clone();
    let error = page
        .evaluate(
            "(() => { throw new Error('boom'); })()",
            Duration::from_secs(10),
        )
        .await
        .expect_err("the exception must be reported");
    assert!(error.contains("boom"), "{error}");
    browser.shutdown().await;
}
