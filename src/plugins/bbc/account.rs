//! BBC account sign-in and renewal, kept on the host so the Wasm plugin
//! never receives credentials or account cookies.

use cookie_store::CookieStore;
use reqwest::{Client, Request, Response, Url, header};
use scraper::{Html, Selector};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const ACCOUNT_ORIGIN: &str = "https://account.bbc.com";
const SESSION: &str = "https://session.bbc.co.uk/session?context=iplayerradio&userOrigin=sounds";
const SIGN_IN: &str = "https://session.bbc.co.uk/session?ptrt=https%3A%2F%2Fwww.bbc.co.uk%2Fsounds&context=iplayerradio&userOrigin=sounds";
const CATALOGUE: &str = "https://rms.api.bbc.co.uk/v2/programmes/playable";
const MAX_PAGE: usize = 1024 * 1024;

pub(in crate::plugins) struct Account {
    path: PathBuf,
    last_renewal: Mutex<Option<Instant>>,
}

impl Account {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_renewal: Mutex::new(None),
        }
    }

    pub fn connected(&self) -> bool {
        std::fs::read(&self.path).ok().is_some_and(|data| {
            let jar = load_cookies(&data);
            has_identity(&jar)
                || access_token(&jar, &Url::parse(CATALOGUE).expect("BBC catalogue URL")).is_some()
        })
    }

    pub async fn sign_in(&self, email: &str, password: &str) -> Result<(), String> {
        let email = email.trim();
        if !email.contains('@') || email.len() > 320 || password.is_empty() || password.len() > 4096
        {
            return Err("Enter your BBC account email address and password".into());
        }
        let mut renewal = self
            .last_renewal
            .try_lock()
            .map_err(|_| "BBC sign-in is already being updated. Try again in a moment.")?;
        let jar = tokio::time::timeout(Duration::from_secs(20), login(email, password))
            .await
            .map_err(|_| "BBC sign-in timed out")??;
        self.save(&jar)?;
        *renewal = None;
        Ok(())
    }

    pub async fn sign_out(&self) -> Result<(), String> {
        let mut renewal = self.last_renewal.lock().await;
        match tokio::fs::remove_file(&self.path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Could not remove the BBC sign-in".into()),
        }
        *renewal = None;
        Ok(())
    }

    pub async fn access_cookie(&self, url: &Url) -> Option<header::HeaderValue> {
        let jar = load_cookies(&tokio::fs::read(&self.path).await.ok()?);
        if let Some(token) = access_token(&jar, url) {
            return sensitive_header(format!("ckns_atkn={token}"));
        }
        if !has_identity(&jar) {
            return None;
        }
        let mut renewal = self.last_renewal.lock().await;
        // Another request may have renewed or removed the account while we waited.
        let mut jar = load_cookies(&tokio::fs::read(&self.path).await.ok()?);
        if let Some(token) = access_token(&jar, url) {
            return sensitive_header(format!("ckns_atkn={token}"));
        }
        if !has_identity(&jar)
            || renewal.is_some_and(|last| last.elapsed() < Duration::from_secs(60))
        {
            return None;
        }
        *renewal = Some(Instant::now());
        let client = client().ok()?;
        request(&client, &mut jar, client.get(SESSION).build().ok()?, false)
            .await
            .ok()?;
        let header = sensitive_header(format!("ckns_atkn={}", access_token(&jar, url)?));
        self.save(&jar).ok()?;
        header
    }

    fn save(&self, jar: &CookieStore) -> Result<(), String> {
        let tmp = self
            .path
            .with_extension(format!("tmp-{:016x}", fastrand::u64(..)));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| "Could not create the private BBC session file")?;
        let result = (|| {
            let cookies: Vec<_> = jar.iter_unexpired().collect();
            serde_json::to_writer(&mut file, &cookies)?;
            file.flush()?;
            file.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result.map_err(|_| "Could not save the BBC session".into())
    }
}

fn load_cookies(data: &[u8]) -> CookieStore {
    if let Ok(jar) = cookie_store::serde::json::load(data) {
        return jar;
    }
    // Preserve accounts configured before the sign-in form.
    let mut jar = CookieStore::default();
    let token = std::str::from_utf8(data).unwrap_or_default().trim();
    if (20..=8192).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\\'))
    {
        let url = Url::parse(CATALOGUE).expect("BBC catalogue URL");
        let _ = jar.parse(&format!("ckns_atkn={token}; Path=/; Secure"), &url);
    }
    jar
}

fn has_identity(jar: &CookieStore) -> bool {
    let url = Url::parse(SESSION).expect("BBC session URL");
    jar.get_request_values(&url)
        .any(|(name, value)| name == "ckns_id" && !value.is_empty())
}

fn access_token<'a>(jar: &'a CookieStore, url: &Url) -> Option<&'a str> {
    jar.get_request_values(url)
        .find_map(|(name, value)| (name == "ckns_atkn" && !value.is_empty()).then_some(value))
}

fn sensitive_header(value: String) -> Option<header::HeaderValue> {
    let mut value = header::HeaderValue::from_str(&value).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn client() -> Result<Client, &'static str> {
    crate::http_client()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .user_agent("Mozilla/5.0 Trill")
        .default_headers(
            [
                (
                    header::ACCEPT,
                    header::HeaderValue::from_static("text/html,application/xhtml+xml"),
                ),
                (
                    header::ACCEPT_LANGUAGE,
                    header::HeaderValue::from_static("en-GB,en;q=0.9"),
                ),
            ]
            .into_iter()
            .collect(),
        )
        .build()
        .map_err(|_| "Could not start BBC sign-in")
}

async fn login(email: &str, password: &str) -> Result<CookieStore, &'static str> {
    let client = client()?;
    let mut jar = CookieStore::default();
    let first = client
        .get(SIGN_IN)
        .build()
        .map_err(|_| "Could not start BBC sign-in")?;
    let email_page = request(&client, &mut jar, first, true).await?;
    let submit_email = sign_in_form(&client, email_page, &[("username", email)])
        .await
        .map_err(|_| "BBC did not return the expected sign-in form")?;
    let password_page = request(&client, &mut jar, submit_email, false).await?;
    let submit_password = sign_in_form(
        &client,
        password_page,
        &[("username", email), ("password", password)],
    )
    .await
    .map_err(|_| "BBC did not accept that account email or requires another sign-in step")?;
    request(&client, &mut jar, submit_password, false).await?;
    let url = Url::parse(CATALOGUE).expect("BBC catalogue URL");
    if has_identity(&jar) && access_token(&jar, &url).is_none() {
        let renew = client
            .get(SESSION)
            .build()
            .map_err(|_| "Could not start the BBC session")?;
        request(&client, &mut jar, renew, false).await?;
    }
    if !has_identity(&jar) || access_token(&jar, &url).is_none() {
        return Err(
            "BBC did not complete sign-in. Check your password and any account prompts on BBC Sounds.",
        );
    }
    Ok(jar)
}

fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "account.bbc.com"
                    | "session.bbc.co.uk"
                    | "session.bbc.com"
                    | "www.bbc.co.uk"
                    | "www.bbc.com"
            )
        )
}

async fn request(
    client: &Client,
    jar: &mut CookieStore,
    mut request: Request,
    two_step: bool,
) -> Result<Response, &'static str> {
    for _ in 0..10 {
        let current = request.url().clone();
        if !allowed(&current) {
            return Err("BBC returned an unexpected sign-in address");
        }
        let cookies = jar
            .get_request_values(&current)
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        if !cookies.is_empty()
            && let Some(header) = sensitive_header(cookies)
        {
            request.headers_mut().insert(header::COOKIE, header);
        }
        let response = client
            .execute(request)
            .await
            .map_err(|_| "Could not reach BBC sign-in")?;
        for value in response.headers().get_all(header::SET_COOKIE) {
            if let Ok(value) = value.to_str() {
                let _ = jar.parse(value, &current);
            }
        }
        if response.status().is_success() {
            return Ok(response);
        }
        if !response.status().is_redirection() {
            return Err("BBC rejected the sign-in request. Try signing in on BBC Sounds first.");
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or("BBC returned an incomplete sign-in redirect")?;
        let mut next = current
            .join(location)
            .map_err(|_| "BBC returned an invalid sign-in address")?;
        // BBC also serves a JavaScript-led sign-in page. Request its
        // two-form HTML version, as used by server-side clients.
        if two_step
            && next.host_str() == Some("account.bbc.com")
            && next.path() == "/auth/identifier/signin"
        {
            next.set_path("/auth");
        }
        // Account fields are only submitted to the verified form action.
        // Never send the POST body a second time to a redirect destination.
        request = client
            .get(next)
            .build()
            .map_err(|_| "BBC returned an invalid sign-in address")?;
    }
    Err("BBC sent too many sign-in redirects")
}

async fn sign_in_form(
    client: &Client,
    mut page: Response,
    credentials: &[(&str, &str)],
) -> Result<Request, ()> {
    let referer = page.url().clone();
    let mut body = Vec::new();
    while let Some(chunk) = page.chunk().await.map_err(|_| ())? {
        if body.len() + chunk.len() > MAX_PAGE {
            return Err(());
        }
        body.extend_from_slice(&chunk);
    }
    form_request(client, &referer, &body, credentials)
}

fn form_request(
    client: &Client,
    referer: &Url,
    body: &[u8],
    credentials: &[(&str, &str)],
) -> Result<Request, ()> {
    let input = if credentials.len() == 1 {
        "username"
    } else {
        "password"
    };
    let html = Html::parse_document(std::str::from_utf8(body).map_err(|_| ())?);
    let forms = Selector::parse("form[method=post i][action]").expect("form selector");
    let field = Selector::parse(&format!("input[name={input}]")).expect("credential selector");
    let hidden = Selector::parse("input[type=hidden][name]").expect("hidden input selector");
    let form = html
        .select(&forms)
        .find(|form| form.select(&field).next().is_some())
        .ok_or(())?;
    let action = referer
        .join(form.attr("action").ok_or(())?)
        .map_err(|_| ())?;
    if referer.origin().ascii_serialization() != ACCOUNT_ORIGIN
        || action.origin().ascii_serialization() != ACCOUNT_ORIGIN
        || !allowed(&action)
        || !(action.path() == "/auth" || action.path().starts_with("/auth/"))
    {
        return Err(());
    }
    let mut fields: Vec<_> = form
        .select(&hidden)
        .filter_map(|input| {
            let name = input.attr("name")?;
            if name == "username" || name == "password" {
                return None;
            }
            Some((name, input.attr("value").unwrap_or("")))
        })
        .collect();
    fields.extend_from_slice(credentials);
    client
        .post(action)
        .header(header::ORIGIN, ACCOUNT_ORIGIN)
        .header(header::REFERER, referer.as_str())
        .form(&fields)
        .build()
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_form_submits_credentials_only_to_the_bbc() {
        let client = client().unwrap();
        let referer = Url::parse("https://account.bbc.com/auth/password").unwrap();
        let fields = [
            ("username", "fixture@example.test"),
            ("password", "fixture+password"),
        ];
        let form = br#"<form method="post" action="/auth/password?one=1&amp;two=2">
            <input name="password" type="password">
            <input name="csrf" type="hidden" value="fixture">
        </form>"#;
        let request = form_request(&client, &referer, form, &fields).unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().query(), Some("one=1&two=2"));
        let body = request.body().and_then(reqwest::Body::as_bytes).unwrap();
        assert_eq!(
            body,
            b"csrf=fixture&username=fixture%40example.test&password=fixture%2Bpassword"
        );
        let external =
            br#"<form method="post" action="//example.test/auth"><input name="password"></form>"#;
        assert!(form_request(&client, &referer, external, &fields).is_err());
    }

    #[test]
    fn can_reuse_existing_token_and_load_expiring_session() {
        let url = Url::parse(CATALOGUE).unwrap();
        let legacy = load_cookies(b"legacy-fixture-session-token");
        assert_eq!(
            access_token(&legacy, &url),
            Some("legacy-fixture-session-token")
        );

        let mut jar = CookieStore::default();
        let issuer = Url::parse(SESSION).unwrap();
        jar.parse(
            "ckns_id=fixture; Domain=bbc.co.uk; Path=/; Max-Age=3600; Secure",
            &issuer,
        )
        .unwrap();
        jar.parse(
            "ckns_atkn=fixture-access; Domain=bbc.co.uk; Path=/; Secure",
            &issuer,
        )
        .unwrap();
        let data = serde_json::to_vec(&jar.iter_unexpired().collect::<Vec<_>>()).unwrap();
        let restored = load_cookies(&data);
        assert!(has_identity(&restored));
        assert_eq!(access_token(&restored, &url), Some("fixture-access"));
        assert!(access_token(&restored, &Url::parse(ACCOUNT_ORIGIN).unwrap()).is_none());
    }
}
