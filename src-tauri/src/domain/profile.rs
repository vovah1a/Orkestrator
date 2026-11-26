use super::types::{AppError, Connection, Control};
use serde_json::Value;
use url::{Host, Url};

fn compact(name: &str) -> String {
    name.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn credential(key: &str) -> bool {
    let key = compact(key);
    matches!(
        key.as_str(),
        "token" | "key" | "sig" | "pwd" | "auth" | "bearer" | "cookie" | "setcookie" | "secretref"
    ) || [
        "apikey",
        "accesskey",
        "subscriptionkey",
        "privatekey",
        "token",
        "password",
        "passwd",
        "secret",
        "secretkey",
        "authorization",
        "credential",
        "credentials",
        "signature",
    ]
    .iter()
    .any(|s| key.ends_with(s))
}

fn secret_argument(text: &str, cli: bool) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let mut words = lower.split_whitespace();
    if matches!(words.next(), Some("bearer" | "basic")) && words.next().is_some() {
        return true;
    }
    if lower.contains("authorization:") {
        return true;
    }
    if let Some((key, _)) = lower.split_once(['=', ':'])
        && credential(key.trim())
    {
        return true;
    }
    (cli || lower.starts_with('-'))
        && lower.starts_with('-')
        && lower.split_whitespace().next().is_some_and(credential)
}

const RESERVED: &str = "id kind name transport enabled model modelid modelname alias clialias provider adapter endpoint baseurl command args env envrefs secretref connection connectionid connections fallback fallbacks fallbackmodels fallbackconnectionids projectid workflowid modeid policy defaults settings overrides stages access network contextlimit capabilities role tool tools instructions effort allowedconnectionids allowedmodelids allowedkinds externalnetwork commands readfiles writefiles allowedfolders protectedfolders allowedtools readpaths writepaths requireapproval unknownusage tokenbudget contexttokens responsetokens maxtokens maxnewtokens maxoutputtokens maxcompletiontokens maxattempts maxcycles maxsubagents timeoutminutes durationminutes parallelism cache compresscontext checks expectedversion versioncontrol budgetcontrol proto prototype constructor";

fn safe_parameter(key: &str, value: &Value) -> bool {
    let normalized = compact(key);
    if credential(key) || RESERVED.split_ascii_whitespace().any(|k| k == normalized) {
        return false;
    }
    fn safe(v: &Value) -> bool {
        match v {
            Value::Array(values) => values.iter().all(safe),
            Value::Object(fields) => fields.iter().all(|(k, v)| safe_parameter(k, v)),
            Value::String(text) => !secret_argument(text, false),
            _ => true,
        }
    }
    safe(value)
}

fn valid_endpoint(text: &str, local: bool) -> bool {
    let Ok(url) = Url::parse(text) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || text.contains(['\\', ' '])
        || text.chars().any(char::is_control)
    {
        return false;
    }
    let path = percent_encoding::percent_decode_str(url.path()).decode_utf8();
    if path.is_err()
        || path
            .unwrap()
            .split('/')
            .any(|p| p.contains(['@', '=', ';', '?', '#']) || credential(p))
    {
        return false;
    }
    if url
        .query_pairs()
        .any(|(k, v)| credential(&k) || secret_argument(&v, false))
    {
        return false;
    }
    !local
        || match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain("localhost")) => true,
            _ => false,
        }
}

pub fn validate(c: &Connection) -> Result<(), AppError> {
    let invalid = |key| AppError::new("invalid", key, "Недопустимое поле подключения");
    if c.parameters.iter().any(|(k, v)| !safe_parameter(k, v)) {
        return Err(invalid("connection.parameters"));
    }
    if c.args.iter().any(|v| secret_argument(v, true)) {
        return Err(invalid("connection.args"));
    }
    for name in c.secret_ref.iter().chain(&c.env_refs) {
        if name.is_empty()
            || name.as_bytes()[0].is_ascii_digit()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(invalid("connection.envRefs"));
        }
    }
    if c.endpoint
        .as_ref()
        .is_some_and(|url| !valid_endpoint(url, c.network == "offline" || c.kind == "local"))
    {
        return Err(invalid("connection.endpoint"));
    }
    if matches!(c.version_control, Control::Strict)
        && c.expected_version
            .as_ref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(invalid("connection.expectedVersion"));
    }
    Ok(())
}
