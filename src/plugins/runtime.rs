//! The guest has linear memory and imports for bounded, host-mediated GETs.

use super::Plugin;
use parking_lot::Mutex;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::Value;
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use wasmi::{
    Caller, Engine, Error, Extern, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
};

const FUEL: u64 = 250_000_000;
const MAX_MEMORY: usize = 32 << 20;
// Some BBC archives publish thousands of episodes in one RSS feed.
const MAX_FETCH: usize = 12 << 20;
const MAX_REPLY: usize = 4 << 20;
const MAX_CACHE: usize = 16 << 20;

/// Resolves only to public addresses, except for the plugin's declared
/// `lan_hosts`, which may also be on the home network.
#[derive(Default)]
struct PublicDns {
    lan: Vec<String>,
}

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        let lan = self.lan.iter().any(|h| h == name.as_str());
        Box::pin(async move {
            let addrs: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| public_ip(address.ip()) || lan && lan_ip(address.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(
                    std::io::Error::other("plugin destination has no public address").into(),
                );
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// A home-network address (never loopback: that's this machine).
fn lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.segments()[0] & 0xfe00 == 0xfc00,
    }
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || a == 0
                || a >= 240
                || a == 100 && (64..128).contains(&b)
                || a == 198 && (18..20).contains(&b))
        }
        IpAddr::V6(ip) => ip.octets()[0] & 0xe0 == 0x20 && ip.segments()[..2] != [0x2001, 0x0db8],
    }
}

pub(super) fn allowed_url(input: &str, hosts: &[String]) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(input).ok()?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    let matches = hosts.iter().any(|name| {
        name.strip_prefix('*')
            .map_or(host == name, |suffix| host.ends_with(suffix))
    });
    (matches && host.parse::<IpAddr>().is_err()).then_some(url)
}

fn client_builder() -> reqwest::ClientBuilder {
    lan_client_builder(Vec::new())
}

fn lan_client_builder(lan: Vec<String>) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .no_proxy()
        .dns_resolver(Arc::new(PublicDns { lan }))
        .timeout(Duration::from_secs(10))
}

pub(super) fn stream_client(hosts: Vec<String>) -> Result<reqwest::Client, String> {
    client_builder()
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 4
                || allowed_url(attempt.url().as_str(), &hosts).is_none()
            {
                attempt.error("Plugin stream redirect is outside its permission")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|e| e.to_string())
}

#[derive(Clone)]
struct Reply {
    fetched_ms: i64,
    data: Arc<[u8]>,
}

struct Cached {
    expires: Instant,
    reply: Reply,
}

pub(super) struct Runtime {
    engine: Engine,
    module: Module,
    client: reqwest::Client,
    cache: Mutex<HashMap<String, Cached>>,
    /// The service's rate limit: the least time between two requests.
    gap: Duration,
    next_request: Mutex<Instant>,
}

impl Runtime {
    pub(super) fn new(bytes: &[u8], gap_ms: u64, lan_hosts: Vec<String>) -> Result<Self, String> {
        let mut config = wasmi::Config::default();
        config.consume_fuel(true).set_max_recursion_depth(128);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(|e| e.to_string())?;
        let client = lan_client_builder(lan_hosts)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            engine,
            module,
            client,
            cache: Mutex::new(HashMap::new()),
            gap: Duration::from_millis(gap_ms),
            next_request: Mutex::new(Instant::now()),
        })
    }

    pub(super) fn invoke(
        plugin: Arc<Plugin>,
        generation: u64,
        input: Value,
    ) -> Result<Value, String> {
        let host = tokio::runtime::Handle::current();
        let runtime = plugin.runtime.as_ref().map_err(Clone::clone)?;
        let body = serde_json::to_vec(&input).map_err(|e| e.to_string())?;
        if body.len() > 16_384 {
            return Err("Plugin request is too large".into());
        }
        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY)
            .instances(1)
            .memories(1)
            .tables(1)
            .table_elements(4096)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(
            &runtime.engine,
            Call {
                plugin: plugin.clone(),
                generation,
                host,
                limits,
                reply: None,
                status: 0,
                requests: 0,
                waited: Duration::ZERO,
                deadline: Instant::now() + Duration::from_secs(if input["operation"] == "action" { 60 } else { 15 }),
            },
        );
        store.limiter(|call| &mut call.limits);
        // Podcast feeds are substantially larger than the other responses.
        let fuel = if input["operation"] == "episodes" { 1_000_000_000 } else { FUEL };
        store.set_fuel(fuel).map_err(|e| e.to_string())?;
        let mut linker = Linker::new(&runtime.engine);
        linker
            .func_wrap("trill", "http_get", http_get)
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("trill", "http_copy", http_copy)
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("trill", "http_post", http_post)
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("trill", "http_status", |caller: Caller<'_, Call>| i32::from(caller.data().status))
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("trill", "http_fetched_ms", |caller: Caller<'_, Call>| {
                caller
                    .data()
                    .reply
                    .as_ref()
                    .map_or(0, |reply| reply.fetched_ms)
            })
            .map_err(|e| e.to_string())?;
        let started = Instant::now();
        let instance = linker
            .instantiate_and_start(&mut store, &runtime.module)
            .map_err(|e| e.to_string())?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or("Missing plugin memory")?;
        let allocate = instance
            .get_typed_func::<i32, i32>(&store, "trill_alloc")
            .map_err(|e| e.to_string())?;
        let run = instance
            .get_typed_func::<(i32, i32), i64>(&store, "trill_run")
            .map_err(|e| e.to_string())?;
        let position = allocate
            .call(&mut store, body.len() as i32)
            .map_err(|e| e.to_string())?;
        memory
            .write(&mut store, position as u32 as usize, &body)
            .map_err(|e| e.to_string())?;
        let result = run
            .call(&mut store, (position, body.len() as i32))
            .map_err(|e| e.to_string())? as u64;
        let took = started.elapsed();
        if took > Duration::from_millis(50) {
            let call = store.data();
            tracing::debug!(target: "trill::slow", "{} {} took {} ms ({} requests, {} ms of them waiting, fuel used {})", plugin.manifest.id, input["operation"].as_str().unwrap_or_default(),
                took.as_millis(), call.requests, call.waited.as_millis(), fuel.saturating_sub(store.get_fuel().unwrap_or(0)));
        }
        let count = result as u32 as usize;
        if count > MAX_REPLY {
            return Err("Plugin response is too large".into());
        }
        let mut body = vec![0; count];
        memory
            .read(&store, (result >> 32) as usize, &mut body)
            .map_err(|e| e.to_string())?;
        let mut output: Value =
            serde_json::from_slice(&body).map_err(|_| "Invalid plugin response")?;
        if let Some(error) = output["error"].as_str() {
            return Err(error.to_string());
        }
        output
            .as_object_mut()
            .and_then(|o| o.remove("result"))
            .ok_or_else(|| "Missing plugin result".into())
    }

    /// POST JSON (never cached, never redirected).
    async fn post(&self, url: reqwest::Url, body: Vec<u8>) -> Result<(u16, Reply), u16> {
        if !self.gap.is_zero() {
            let start = {
                let mut next = self.next_request.lock();
                let start = (*next).max(Instant::now());
                *next = start + self.gap;
                start
            };
            tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        }
        let mut response = self.client.post(url)
            .timeout(Duration::from_secs(55))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send().await.map_err(|_| 502u16)?;
        let status = response.status().as_u16();
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| 502u16)? {
            if data.len() + chunk.len() > MAX_FETCH {
                return Err(413);
            }
            data.extend_from_slice(&chunk);
        }
        Ok((status, Reply { data: data.into(), fetched_ms: chrono::Utc::now().timestamp_millis() }))
    }

    async fn fetch(
        &self,
        mut url: reqwest::Url,
        hosts: &[String],
        cache_secs: u64,
        bbc_cookie: Option<reqwest::header::HeaderValue>,
    ) -> Result<Reply, u16> {
        let cache_secs = if bbc_cookie.is_some() { 0 } else { cache_secs };
        let key = url.to_string();
        if cache_secs > 0
            && let Some(entry) = self
                .cache
                .lock()
                .get(&key)
                .filter(|c| c.expires > Instant::now())
        {
            return Ok(entry.reply.clone());
        }
        if !self.gap.is_zero() {
            let start = {
                let mut next = self.next_request.lock();
                let start = (*next).max(Instant::now());
                *next = start + self.gap;
                start
            };
            tokio::time::sleep_until(tokio::time::Instant::from_std(start)).await;
        }
        for hop in 0..4 {
            let mut request = self.client.get(url.clone());
            if hop == 0 && let Some(cookie) = &bbc_cookie {
                request = request.header(reqwest::header::COOKIE, cookie.clone());
            }
            let mut response = request.send()
                .await
                .map_err(|_| 502u16)?;
            if response.status().is_redirection() {
                let next = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| url.join(v).ok())
                    .ok_or(502u16)?;
                url = allowed_url(next.as_str(), hosts).ok_or(403u16)?;
                continue;
            }
            // A busy service (503) gets one more try after a pause.
            if response.status().as_u16() == 503 && hop == 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
                response = self.client.get(url.clone()).send().await.map_err(|_| 502u16)?;
            }
            if !response.status().is_success() {
                return Err(response.status().as_u16());
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| 502u16)? {
                if body.len() + chunk.len() > MAX_FETCH {
                    return Err(413);
                }
                body.extend_from_slice(&chunk);
            }
            let reply = Reply {
                data: body.into(),
                fetched_ms: chrono::Utc::now().timestamp_millis(),
            };
            if cache_secs > 0 {
                let mut cache = self.cache.lock();
                let now = Instant::now();
                cache.retain(|_, entry| entry.expires > now);
                if cache.len() >= 256
                    || cache
                        .values()
                        .map(|entry| entry.reply.data.len())
                        .sum::<usize>()
                        + reply.data.len()
                        > MAX_CACHE
                {
                    cache.clear();
                }
                cache.insert(
                    key,
                    Cached {
                        expires: now + Duration::from_secs(cache_secs.min(86400)),
                        reply: reply.clone(),
                    },
                );
            }
            return Ok(reply);
        }
        Err(502)
    }
}

struct Call {
    plugin: Arc<Plugin>,
    generation: u64,
    host: tokio::runtime::Handle,
    limits: StoreLimits,
    reply: Option<Reply>,
    /// The HTTP status of the last POST.
    status: u16,
    requests: u8,
    deadline: Instant,
    /// Time spent in the host's HTTP functions, for the slow-call log.
    waited: Duration,
}

fn memory(caller: &Caller<'_, Call>) -> Result<Memory, Error> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| Error::new("Missing plugin memory"))
}

fn http_get(
    mut caller: Caller<'_, Call>,
    offset: i32,
    length: i32,
    cache_secs: i32,
) -> Result<i32, Error> {
    if !(1..=4096).contains(&length) {
        return Ok(-400);
    }
    let mut buffer = vec![0; length as usize];
    memory(&caller)?
        .read(&caller, offset as u32 as usize, &mut buffer)
        .map_err(|e| Error::new(e.to_string()))?;
    let url = std::str::from_utf8(&buffer).map_err(|_| Error::new("Invalid plugin URL"))?;
    let ctx = caller.data_mut();
    ctx.reply = None;
    ctx.requests += 1;
    if ctx.requests > 4 || !ctx.plugin.authorized(ctx.generation, "network") {
        return Err(Error::new("Plugin network permission or request limit"));
    }
    let hosts = &ctx.plugin.manifest.http_hosts;
    let Some(url) = allowed_url(url, hosts) else {
        return Err(Error::new("Plugin destination is outside its permission"));
    };
    let runtime = ctx
        .plugin
        .runtime
        .as_ref()
        .map_err(|e| Error::new(e.clone()))?;
    let mut changes = ctx.plugin.revision.subscribe();
    let wait = ctx.deadline.saturating_duration_since(Instant::now());
    let asked = Instant::now();
    let result = ctx.host.block_on(async {
        if *changes.borrow_and_update() != ctx.generation { return Err(403u16); }
        tokio::select! {
            _ = changes.changed() => Err(403u16),
            response = tokio::time::timeout(wait, async {
                let bbc_cookie = ctx.plugin.bbc_cookie(&url).await;
                runtime.fetch(url, hosts, cache_secs.max(0) as u64, bbc_cookie).await
            }) => {
                response.unwrap_or(Err(504u16))
            }
        }
    });
    ctx.waited += asked.elapsed();
    match result {
        Ok(reply) => {
            let length = reply.data.len() as i32;
            ctx.reply = Some(reply);
            Ok(length)
        }
        Err(code) => Ok(-i32::from(code)),
    }
}

/// POST a JSON body. Returns the reply's length whatever its status (read
/// the status with `http_status`, the body with `http_copy`), or a negative
/// code when no reply came.
fn http_post(
    mut caller: Caller<'_, Call>,
    url_offset: i32,
    url_length: i32,
    body_offset: i32,
    body_length: i32,
) -> Result<i32, Error> {
    if !(1..=4096).contains(&url_length) || !(0..=65536).contains(&body_length) {
        return Ok(-400);
    }
    let mut url = vec![0; url_length as usize];
    let mut body = vec![0; body_length as usize];
    let mem = memory(&caller)?;
    mem.read(&caller, url_offset as u32 as usize, &mut url).map_err(|e| Error::new(e.to_string()))?;
    mem.read(&caller, body_offset as u32 as usize, &mut body).map_err(|e| Error::new(e.to_string()))?;
    let url = String::from_utf8(url).map_err(|_| Error::new("Invalid plugin URL"))?;
    let ctx = caller.data_mut();
    ctx.reply = None;
    ctx.status = 0;
    ctx.requests += 1;
    if ctx.requests > 4 || !ctx.plugin.authorized(ctx.generation, "network") {
        return Err(Error::new("Plugin network permission or request limit"));
    }
    let hosts = &ctx.plugin.manifest.http_hosts;
    let Some(url) = allowed_url(&url, hosts) else {
        return Err(Error::new("Plugin destination is outside its permission"));
    };
    let runtime = ctx.plugin.runtime.as_ref().map_err(|e| Error::new(e.clone()))?;
    let wait = ctx.deadline.saturating_duration_since(Instant::now());
    let result = ctx.host.block_on(async {
        tokio::time::timeout(wait, runtime.post(url, body)).await.unwrap_or(Err(504u16))
    });
    match result {
        Ok((status, reply)) => {
            let length = reply.data.len() as i32;
            ctx.status = status;
            ctx.reply = Some(reply);
            Ok(length)
        }
        Err(code) => Ok(-i32::from(code)),
    }
}

fn http_copy(mut caller: Caller<'_, Call>, offset: i32, length: i32) -> Result<(), Error> {
    let reply = caller
        .data()
        .reply
        .as_ref()
        .ok_or_else(|| Error::new("Missing HTTP response"))?;
    if length as usize != reply.data.len() {
        return Err(Error::new("Unexpected plugin response size"));
    }
    let data = reply.data.clone();
    memory(&caller)?
        .write(&mut caller, offset as u32 as usize, &data)
        .map_err(|e| Error::new(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_loop_exhausts_fuel_without_growing_the_host_stack() {
        // (module (func (export "run") (loop (br 0))))
        let module = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x03\x02\x01\0\x07\x07\x01\x03run\0\0\x0a\x09\x01\x07\0\x03\x40\x0c\0\x0b\x0b";
        let runtime = Runtime::new(module, 0, Vec::new()).unwrap();
        let linker = Linker::<()>::new(&runtime.engine);
        let mut store = Store::new(&runtime.engine, ());
        store.set_fuel(1_000_000).unwrap();
        let instance = linker
            .instantiate_and_start(&mut store, &runtime.module)
            .unwrap();
        let run = instance.get_typed_func::<(), ()>(&store, "run").unwrap();
        assert!(
            run.call(&mut store, ())
                .unwrap_err()
                .to_string()
                .contains("fuel")
        );
    }

    #[test]
    fn outbound_permissions_require_https_on_a_declared_dns_host() {
        let hosts = vec!["api.example.com".into(), "*.media.example.com".into()];
        assert!(allowed_url("https://api.example.com/v1", &hosts).is_some());
        assert!(allowed_url("https://a.media.example.com/file", &hosts).is_some());
        assert!(allowed_url("https://api.example.com.evil.test/", &hosts).is_none());
        assert!(allowed_url("https://api.example.com:444/", &hosts).is_none());
        assert!(allowed_url("http://api.example.com/", &hosts).is_none());
        assert!(allowed_url("https://guest@api.example.com/", &hosts).is_none());
        assert!(!public_ip("127.0.0.1".parse().unwrap()));
        assert!(!public_ip("::ffff:127.0.0.1".parse().unwrap()));
    }
}
