use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;
use serde_json::Value;

pub const TOKEN_ENDPOINT: &str = "login/token.php";
pub const SERVICE_ENDPOINT: &str = "webservice/rest/server.php";
pub const DEFAULT_SERVICE_SHORTNAME: &str = "moodle_mobile_app";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoodleError {
    InvalidConfig(&'static str),
    InvalidSite(String),
    NotConfigured(&'static str),
    Http(u16),
    Moodle {
        code: String,
        exception: Option<String>,
    },
    Transport(String),
    Decode,
}

impl MoodleError {
    pub fn is_token_rejected(&self) -> bool {
        matches!(
            self,
            Self::Moodle { code, .. }
                if matches!(code.as_str(), "invalidtoken" | "expiredtoken")
        )
    }

    /// Moodle's REST auth layer rejects the token before executing the activity
    /// function. Activity-level exceptions must not trigger write-tool retries.
    pub fn is_pre_dispatch_rejection(&self) -> bool {
        self.is_token_rejected()
            && matches!(
                self,
                Self::Moodle { exception: Some(ex), .. } if ex == "webservice_access_exception"
            )
    }

    pub fn auth_failure_kind(&self) -> yadori_plugin_sdk::auth::AuthFailureKind {
        if self.is_pre_dispatch_rejection() {
            yadori_plugin_sdk::auth::AuthFailureKind::PreDispatchTokenRejected
        } else if self.is_token_rejected() {
            yadori_plugin_sdk::auth::AuthFailureKind::TokenRejected
        } else {
            yadori_plugin_sdk::auth::AuthFailureKind::NotAuth
        }
    }
}

impl fmt::Display for MoodleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Security invariant: never include response bodies, URLs, or wstoken values in errors.
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid Moodle configuration: {msg}"),
            Self::InvalidSite(msg) => write!(f, "invalid Moodle site selection: {msg}"),
            Self::NotConfigured(msg) => write!(f, "Moodle plugin not configured: {msg}"),
            Self::Http(status) => write!(f, "Moodle returned HTTP {status}"),
            Self::Moodle { code, .. } => write!(f, "Moodle rejected the request ({code})"),
            Self::Transport(msg) => write!(f, "Moodle transport failed: {msg}"),
            Self::Decode => f.write_str("invalid Moodle JSON response"),
        }
    }
}

pub type HttpGetResponse = (u16, Vec<(String, String)>, Vec<u8>);

pub trait MoodleHttp {
    fn post_form(&self, url: &str, form: &[(String, String)]) -> Result<(u16, Vec<u8>), String>;

    fn get_bytes(&self, url: &str) -> Result<HttpGetResponse, String> {
        let _ = url;
        Err("GET requests not supported by transport".into())
    }
}

#[derive(Debug, Clone)]
pub struct DownloadedFile {
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct MoodleExceptionBody {
    exception: Option<String>,
    errorcode: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginTokenResponse {
    token: Option<String>,
    errorcode: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SiteSlot {
    Primary,
    Site2,
    Site3,
    Site4,
}

impl SiteSlot {
    pub const fn slot_name(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Site2 => "site_2",
            Self::Site3 => "site_3",
            Self::Site4 => "site_4",
        }
    }

    pub const fn secret_keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Primary => ("moodle_token", "moodle_username", "moodle_password"),
            Self::Site2 => (
                "site_2_moodle_token",
                "site_2_moodle_username",
                "site_2_moodle_password",
            ),
            Self::Site3 => (
                "site_3_moodle_token",
                "site_3_moodle_username",
                "site_3_moodle_password",
            ),
            Self::Site4 => (
                "site_4_moodle_token",
                "site_4_moodle_username",
                "site_4_moodle_password",
            ),
        }
    }

    fn matches_selector(self, selector_lower: &str) -> bool {
        if self.slot_name() == selector_lower {
            return true;
        }
        self == Self::Primary && selector_lower == "site_1"
    }

    fn is_reserved_name(selector_lower: &str) -> bool {
        matches!(
            selector_lower,
            "primary" | "site_1" | "site_2" | "site_3" | "site_4"
        )
    }
}

#[derive(Debug, Clone)]
pub struct MoodleCredentials {
    pub token: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl MoodleCredentials {
    pub fn static_token(&self) -> Option<&str> {
        self.token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn has_password_credentials(&self) -> bool {
        let has_user = self
            .username
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let has_pass = self.password.as_deref().is_some_and(|s| !s.is_empty());
        has_user && has_pass
    }

    pub fn auth_mode(&self) -> &'static str {
        match (
            self.static_token().is_some(),
            self.has_password_credentials(),
        ) {
            (true, true) => "token+password",
            (true, false) => "token",
            (false, true) => "password",
            (false, false) => "unconfigured",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModileConfig {
    pub base_url: String,
    #[serde(default)]
    pub service: Option<String>,
}

impl ModileConfig {
    pub fn normalized_base_url(&self) -> Result<String, MoodleError> {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        let rest = trimmed
            .strip_prefix("https://")
            .ok_or(MoodleError::InvalidConfig(
                "base_url must use https:// scheme",
            ))?;
        if trimmed.chars().any(char::is_whitespace)
            || rest.contains('?')
            || rest.contains('#')
            || rest.contains('@')
        {
            return Err(MoodleError::InvalidConfig(
                "base_url must not contain credentials, query, fragment, or whitespace",
            ));
        }
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty() {
            return Err(MoodleError::InvalidConfig("base_url host is empty"));
        }
        Ok(trimmed.to_string())
    }

    pub fn host(&self) -> Result<String, MoodleError> {
        let normalized = self.normalized_base_url()?;
        Ok(host_and_port(&normalized)?.0)
    }

    pub fn host_and_port(&self) -> Result<(String, u16), MoodleError> {
        let normalized = self.normalized_base_url()?;
        host_and_port(&normalized)
    }

    pub fn service_shortname(&self) -> &str {
        self.service
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SERVICE_SHORTNAME)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SiteEntryConfig {
    #[serde(default)]
    pub alias: Option<String>,
    pub base_url: String,
    #[serde(default)]
    pub service: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModileMultiConfig {
    #[serde(default)]
    pub default_site: Option<String>,
    #[serde(default)]
    pub site_label: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub site_2: Option<SiteEntryConfig>,
    #[serde(default)]
    pub site_3: Option<SiteEntryConfig>,
    #[serde(default)]
    pub site_4: Option<SiteEntryConfig>,
}

#[derive(Debug, Clone)]
pub struct ResolvedSite {
    pub slot: SiteSlot,
    pub alias: Option<String>,
    pub config: ModileConfig,
}

impl ResolvedSite {
    pub fn host(&self) -> Result<String, MoodleError> {
        self.config.host()
    }

    pub fn identifier(&self) -> &str {
        self.alias
            .as_deref()
            .unwrap_or_else(|| self.slot.slot_name())
    }
}

fn clean_opt(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl ModileMultiConfig {
    pub fn configured_sites(&self) -> Result<Vec<ResolvedSite>, MoodleError> {
        let mut sites = Vec::new();
        let mut seen_aliases = BTreeSet::new();

        let mut push_entry = |slot: SiteSlot,
                              alias: Option<String>,
                              base_url: String,
                              service: Option<String>|
         -> Result<(), MoodleError> {
            let trimmed_url = base_url.trim();
            if trimmed_url.is_empty() {
                return Ok(());
            }
            let config = ModileConfig {
                base_url: trimmed_url.to_string(),
                service: clean_opt(&service),
            };
            // Validate HTTPS/URL constraints upfront without including the URL in errors.
            config.normalized_base_url()?;
            let clean_alias = clean_opt(&alias);
            if let Some(ref a) = clean_alias {
                let lower = a.to_ascii_lowercase();
                if SiteSlot::is_reserved_name(&lower) && !slot.matches_selector(&lower) {
                    return Err(MoodleError::InvalidConfig(
                        "site alias must not collide with another slot name",
                    ));
                }
                if !seen_aliases.insert(lower) {
                    return Err(MoodleError::InvalidConfig(
                        "duplicate site alias across configured Moodle sites",
                    ));
                }
            }
            sites.push(ResolvedSite {
                slot,
                alias: clean_alias,
                config,
            });
            Ok(())
        };

        if let Some(ref base_url) = self.base_url {
            push_entry(
                SiteSlot::Primary,
                self.site_label.clone(),
                base_url.clone(),
                self.service.clone(),
            )?;
        }
        for (slot, entry_opt) in [
            (SiteSlot::Site2, &self.site_2),
            (SiteSlot::Site3, &self.site_3),
            (SiteSlot::Site4, &self.site_4),
        ] {
            if let Some(entry) = entry_opt {
                push_entry(
                    slot,
                    entry.alias.clone(),
                    entry.base_url.clone(),
                    entry.service.clone(),
                )?;
            }
        }

        if sites.is_empty() {
            return Err(MoodleError::NotConfigured(
                "at least one Moodle site base_url must be configured",
            ));
        }
        Ok(sites)
    }

    pub fn resolve_site(&self, requested: Option<&str>) -> Result<ResolvedSite, MoodleError> {
        let sites = self.configured_sites()?;
        let selector = requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.default_site
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });

        let Some(selector) = selector else {
            return Ok(sites[0].clone());
        };
        let lower = selector.to_ascii_lowercase();
        if let Some(found) = sites.iter().find(|s| {
            s.slot.matches_selector(&lower)
                || s.alias
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(&lower))
        }) {
            return Ok(found.clone());
        }

        let available: Vec<String> = sites
            .iter()
            .map(|s| match &s.alias {
                Some(a) => format!("{a} ({})", s.slot.slot_name()),
                None => s.slot.slot_name().to_string(),
            })
            .collect();
        Err(MoodleError::InvalidSite(format!(
            "unknown site; available: {}",
            available.join(", ")
        )))
    }

    pub fn default_site_identifier(&self) -> Result<String, MoodleError> {
        Ok(self.resolve_site(None)?.identifier().to_string())
    }
}

pub fn host_and_port(url: &str) -> Result<(String, u16), MoodleError> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or(MoodleError::InvalidConfig("URL must use https:// scheme"))?;
    if trimmed.chars().any(char::is_whitespace) || rest.contains('#') || rest.contains('@') {
        return Err(MoodleError::InvalidConfig(
            "URL must not contain credentials, fragment, or whitespace",
        ));
    }
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(MoodleError::InvalidConfig("URL host is empty"));
    }
    if let Some(ipv6_rest) = authority.strip_prefix('[') {
        let (host, after) = ipv6_rest
            .split_once(']')
            .ok_or(MoodleError::InvalidConfig("invalid IPv6 host in URL"))?;
        if host.is_empty() {
            return Err(MoodleError::InvalidConfig("URL host is empty"));
        }
        let port = if after.is_empty() {
            443
        } else if let Some(port_str) = after.strip_prefix(':') {
            let parsed = port_str
                .parse::<u16>()
                .map_err(|_| MoodleError::InvalidConfig("invalid port in URL"))?;
            if parsed == 0 {
                return Err(MoodleError::InvalidConfig("invalid port in URL"));
            }
            parsed
        } else {
            return Err(MoodleError::InvalidConfig("invalid authority in URL"));
        };
        Ok((host.to_ascii_lowercase(), port))
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() {
            return Err(MoodleError::InvalidConfig("URL host is empty"));
        }
        let parsed = port_str
            .parse::<u16>()
            .map_err(|_| MoodleError::InvalidConfig("invalid port in URL"))?;
        if parsed == 0 {
            return Err(MoodleError::InvalidConfig("invalid port in URL"));
        }
        Ok((host.to_ascii_lowercase(), parsed))
    } else {
        Ok((authority.to_ascii_lowercase(), 443))
    }
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    percent_encode_into(input, &mut out);
    out
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn strip_token_query(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            !pair.is_empty() && !key.eq_ignore_ascii_case("token")
        })
        .collect();
    if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    }
}

/// Downloads a Moodle plugin file only when its URL matches the configured site's
/// exact HTTPS `(host, port)`. Never attaches the token to a cross-origin URL.
pub fn download_plugin_file(
    config: &ModileConfig,
    token: &str,
    fileurl: &str,
    http: &dyn MoodleHttp,
) -> Result<DownloadedFile, MoodleError> {
    let expected = config.host_and_port()?;
    let actual = host_and_port(fileurl)?;
    if actual != expected {
        return Err(MoodleError::InvalidConfig(
            "file URL host does not match configured Moodle site",
        ));
    }
    let clean_url = strip_token_query(fileurl.trim());
    let sep = if clean_url.contains('?') { '&' } else { '?' };
    let authed_url = format!("{clean_url}{sep}token={}", percent_encode(token));

    let (status, headers, bytes) = http.get_bytes(&authed_url).map_err(|e| {
        MoodleError::Transport(yadori_plugin_sdk::auth::redact_secrets(&e, &[token]))
    })?;
    if !(200..300).contains(&status) {
        return Err(MoodleError::Http(status));
    }
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(MoodleError::Decode);
    }
    if let Ok(err) = serde_json::from_slice::<MoodleExceptionBody>(&bytes)
        && (err.exception.is_some() || err.error.is_some())
    {
        return Err(MoodleError::Moodle {
            code: err.errorcode.unwrap_or_else(|| "unknownerror".to_string()),
            exception: err.exception,
        });
    }
    let content_type = headers
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v);
    Ok(DownloadedFile {
        content_type,
        bytes,
    })
}

pub fn encode_form(fields: &[(String, String)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        percent_encode_into(k, &mut out);
        out.push('=');
        percent_encode_into(v, &mut out);
    }
    out
}

fn percent_encode_into(input: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
}

pub fn fetch_login_token(
    config: &ModileConfig,
    creds: &MoodleCredentials,
    http: &dyn MoodleHttp,
) -> Result<String, MoodleError> {
    let username = creds
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let password = creds.password.as_deref().filter(|s| !s.is_empty());
    let (Some(username), Some(password)) = (username, password) else {
        return Err(MoodleError::NotConfigured(
            "secret 'moodle_token' (or both username and password for this site) is required",
        ));
    };

    let base = config.normalized_base_url()?;
    let url = format!("{base}/{TOKEN_ENDPOINT}");
    let form = vec![
        ("username".to_string(), username.to_string()),
        ("password".to_string(), password.to_string()),
        (
            "service".to_string(),
            config.service_shortname().to_string(),
        ),
    ];
    let (status, body) = http.post_form(&url, &form).map_err(|e| {
        MoodleError::Transport(yadori_plugin_sdk::auth::redact_secrets(&e, &[password]))
    })?;
    if !(200..300).contains(&status) {
        return Err(MoodleError::Http(status));
    }
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(MoodleError::Decode);
    }
    let parsed: LoginTokenResponse =
        serde_json::from_slice(&body).map_err(|_| MoodleError::Decode)?;
    if let Some(tok) = parsed.token.filter(|t| !t.trim().is_empty()) {
        return Ok(tok);
    }
    if parsed.error.is_some() || parsed.errorcode.is_some() {
        return Err(MoodleError::Moodle {
            code: parsed
                .errorcode
                .unwrap_or_else(|| "invalidlogin".to_string()),
            exception: None,
        });
    }
    Err(MoodleError::Decode)
}

pub fn resolve_token(
    config: &ModileConfig,
    creds: &MoodleCredentials,
    http: &dyn MoodleHttp,
) -> Result<String, MoodleError> {
    if let Some(tok) = creds.static_token() {
        return Ok(tok.to_string());
    }
    fetch_login_token(config, creds, http)
}

pub fn call_function(
    config: &ModileConfig,
    token: &str,
    wsfunction: &str,
    params: Vec<(String, String)>,
    http: &dyn MoodleHttp,
) -> Result<Value, MoodleError> {
    let base = config.normalized_base_url()?;
    let url = format!("{base}/{SERVICE_ENDPOINT}");
    let mut form = vec![
        ("wstoken".to_string(), token.to_string()),
        ("wsfunction".to_string(), wsfunction.to_string()),
        ("moodlewsrestformat".to_string(), "json".to_string()),
    ];
    form.extend(params);

    let (status, body) = http.post_form(&url, &form).map_err(|e| {
        MoodleError::Transport(yadori_plugin_sdk::auth::redact_secrets(&e, &[token]))
    })?;
    if !(200..300).contains(&status) {
        return Err(MoodleError::Http(status));
    }
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(MoodleError::Decode);
    }
    if let Ok(err) = serde_json::from_slice::<MoodleExceptionBody>(&body)
        && (err.exception.is_some() || err.error.is_some())
    {
        return Err(MoodleError::Moodle {
            code: err.errorcode.unwrap_or_else(|| "unknownerror".to_string()),
            exception: err.exception,
        });
    }
    serde_json::from_slice::<Value>(&body).map_err(|_| MoodleError::Decode)
}

pub fn push_indexed<T: ToString>(
    params: &mut Vec<(String, String)>,
    key: &str,
    values: impl Iterator<Item = T>,
) {
    for (idx, val) in values.enumerate() {
        params.push((format!("{key}[{idx}]"), val.to_string()));
    }
}

pub fn push_name_values(
    params: &mut Vec<(String, String)>,
    prefix: &str,
    values: &[(String, String)],
) {
    for (idx, (name, value)) in values.iter().enumerate() {
        params.push((format!("{prefix}[{idx}][name]"), name.clone()));
        params.push((format!("{prefix}[{idx}][value]"), value.clone()));
    }
}
