//! HTTP and HTTPS requests for extension code (`http.request`,
//! `https.request`, `fetch`): reqwest on the host's event loop, the body
//! handed to JavaScript chunk by chunk as it arrives.
//!
//! As in Node, `http` / `https` do not follow redirects (the response is
//! the 3xx); `fetch` asks for them to be followed. Proxy settings from the
//! environment and the system are ignored for now; certificates are checked
//! against the system's roots.
//!
//! Events reach JavaScript through `onEvent(kind, a, b, c)`:
//! `response` (status, status text, `[[name, value]…]`, final URL), `data`
//! (bytes), `end`, `error` (message, code).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rquickjs::{Array, CatchResultExt, Ctx, Function, IntoJs, Object, Result, TypedArray, Value};

thread_local! {
    /// Clients are reused (connection pools): one that follows redirects
    /// (fetch) and one that does not (Node's http / https).
    static CLIENTS: RefCell<Option<(reqwest::Client, reqwest::Client)>> = const { RefCell::new(None) };
}

fn client(follow: bool) -> std::result::Result<reqwest::Client, String> {
    CLIENTS.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            let build = |policy: reqwest::redirect::Policy| reqwest::Client::builder().no_proxy().redirect(policy).connect_timeout(Duration::from_secs(30)).user_agent("ide2-extension-host").build();
            let follow = build(reqwest::redirect::Policy::limited(20)).map_err(|e| e.to_string())?;
            let manual = build(reqwest::redirect::Policy::none()).map_err(|e| e.to_string())?;
            *c = Some((follow, manual));
        }
        let (f, m) = c.as_ref().expect("just set");
        Ok(if follow { f.clone() } else { m.clone() })
    })
}

fn emit<'js>(ctx: &Ctx<'js>, f: &Function<'js>, args: (&str, Value<'js>, Value<'js>, Value<'js>, Value<'js>)) {
    if let Err(e) = f.call::<_, ()>(args).catch(ctx) {
        eprintln!("extension host: http handler: {e}");
    }
}

/// Node's error codes for what can go wrong on the way.
fn error_code(e: &reqwest::Error) -> &'static str {
    let text = format!("{e:?}").to_ascii_lowercase();
    if e.is_timeout() {
        "ETIMEDOUT"
    } else if text.contains("dns") || text.contains("failed to lookup") || text.contains("nodename nor servname") {
        "ENOTFOUND"
    } else if text.contains("refused") {
        "ECONNREFUSED"
    } else if text.contains("certificate") || text.contains("tls") || text.contains("ssl") {
        "UNABLE_TO_VERIFY_LEAF_SIGNATURE"
    } else if e.is_connect() {
        "ECONNRESET"
    } else {
        "ECONNRESET"
    }
}

/// `__host.httpRequest({ method, url, headers: [[k, v]…], body, follow,
/// timeoutMs }, onEvent)` → `{ abort() }`.
pub fn request<'js>(ctx: Ctx<'js>, opts: Object<'js>, on_event: Function<'js>) -> Result<Object<'js>> {
    let method: String = opts.get::<_, Option<String>>("method")?.unwrap_or_else(|| "GET".into());
    let url: String = opts.get("url")?;
    let follow = opts.get::<_, Option<bool>>("follow")?.unwrap_or(false);
    let timeout_ms = opts.get::<_, Option<f64>>("timeoutMs")?.unwrap_or(0.0);
    let body: Option<Vec<u8>> = opts.get::<_, Value>("body").ok().filter(|v| !v.is_undefined() && !v.is_null()).and_then(|v| crate::native::bytes_of(&v));
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Ok(Some(list)) = opts.get::<_, Option<Array>>("headers") {
        for pair in list.iter::<Array>().flatten() {
            if let (Ok(k), Ok(v)) = (pair.get::<rquickjs::Coerced<String>>(0), pair.get::<rquickjs::Coerced<String>>(1)) {
                headers.push((k.0, v.0));
            }
        }
    }
    let handle = Object::new(ctx.clone())?;
    let aborted = Rc::new(Cell::new(false));
    let wake = Rc::new(tokio::sync::Notify::new());
    {
        let (aborted, wake) = (aborted.clone(), wake.clone());
        handle.set(
            "abort",
            Function::new(ctx.clone(), move || {
                aborted.set(true);
                wake.notify_one();
            })?,
        )?;
    }
    let fail = |ctx: &Ctx<'js>, f: &Function<'js>, msg: String, code: &str| {
        let m = msg.into_js(ctx).unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
        let c = code.into_js(ctx).unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
        emit(ctx, f, ("error", m, c, Value::new_undefined(ctx.clone()), Value::new_undefined(ctx.clone())));
    };
    let client = match client(follow) {
        Ok(c) => c,
        Err(e) => {
            let (ctx2, f) = (ctx.clone(), on_event.clone());
            ctx.spawn(async move { fail(&ctx2, &f, format!("could not set up HTTP: {e}"), "EPROTO") });
            return Ok(handle);
        }
    };
    let parsed_method = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut req = client.request(parsed_method, &url);
    for (k, v) in headers {
        // reqwest sets these itself from the body and the URL.
        if k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("connection") {
            continue;
        }
        req = req.header(k, v);
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    if timeout_ms > 0.0 {
        req = req.timeout(Duration::from_millis(timeout_ms as u64));
    }
    let (ctx2, f) = (ctx.clone(), on_event.clone());
    ctx.spawn(async move {
        let undef = || Value::new_undefined(ctx2.clone());
        let sent = tokio::select! {
            r = req.send() => Some(r),
            _ = wake.notified() => None,
        };
        let mut resp = match sent {
            None => return,
            Some(Err(e)) => {
                let code = error_code(&e);
                fail(&ctx2, &f, format!("{} {url}: {e}", method.to_ascii_uppercase()), code);
                return;
            }
            Some(Ok(r)) => r,
        };
        if aborted.get() {
            return;
        }
        let status = resp.status();
        let list = match Array::new(ctx2.clone()) {
            Ok(a) => a,
            Err(_) => return,
        };
        for (i, (k, v)) in resp.headers().iter().enumerate() {
            if let Ok(pair) = Array::new(ctx2.clone()) {
                let _ = pair.set(0, k.as_str());
                let _ = pair.set(1, String::from_utf8_lossy(v.as_bytes()).into_owned());
                let _ = list.set(i, pair);
            }
        }
        let final_url = resp.url().to_string();
        emit(
            &ctx2,
            &f,
            (
                "response",
                Value::new_int(ctx2.clone(), status.as_u16() as i32),
                status.canonical_reason().unwrap_or("").into_js(&ctx2).unwrap_or_else(|_| undef()),
                list.into_value(),
                final_url.into_js(&ctx2).unwrap_or_else(|_| undef()),
            ),
        );
        loop {
            let next = tokio::select! {
                c = resp.chunk() => Some(c),
                _ = wake.notified() => None,
            };
            match next {
                None => return,
                Some(Ok(Some(bytes))) => {
                    if aborted.get() {
                        return;
                    }
                    if let Ok(arr) = TypedArray::<u8>::new(ctx2.clone(), bytes.to_vec()) {
                        emit(&ctx2, &f, ("data", arr.into_value(), undef(), undef(), undef()));
                    }
                }
                Some(Ok(None)) => {
                    emit(&ctx2, &f, ("end", undef(), undef(), undef(), undef()));
                    return;
                }
                Some(Err(e)) => {
                    let code = error_code(&e);
                    fail(&ctx2, &f, format!("{url}: {e}"), code);
                    return;
                }
            }
        }
    });
    Ok(handle)
}
