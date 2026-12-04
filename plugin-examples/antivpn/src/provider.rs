//! Provider URL building, JSON response parsing, and allow/block decision rules.

use sweep_pdk::serde_json::{self, Value};

use crate::config::{Config, CountryMode, Provider};

/// Normalized result returned by a VPN/proxy lookup provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookupResult {
    pub is_vpn: bool,
    pub is_hosting: bool,
    pub country: Option<String>,
    pub kind_label: Option<String>,
}

/// Coarse category used to rate-limit warnings to once per error kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProviderErrorKind {
    Transport,
    HttpStatus(u16),
    InvalidJson,
    ApiError,
}

/// Error produced while contacting or parsing a provider response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub message: String,
}

/// Decision made by applying [`Config`] rules to a [`LookupResult`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Block {
        kick_message: String,
        reason: String,
    },
}

/// Builds the lookup URL for `provider` and `ip`.
pub fn build_lookup_url(provider: Provider, ip: &str, api_key: &str) -> String {
    match provider {
        Provider::Proxycheck => {
            let trimmed_key = api_key.trim();
            if trimmed_key.is_empty() {
                format!("https://proxycheck.io/v2/{ip}?vpn=1&asn=1")
            } else {
                format!(
                    "https://proxycheck.io/v2/{ip}?vpn=1&asn=1&key={}",
                    encode_query_component(trimmed_key)
                )
            }
        }
        Provider::IpApi => {
            format!("http://ip-api.com/json/{ip}?fields=status,message,proxy,hosting,countryCode")
        }
    }
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

/// Parses an HTTP response from `provider` for `ip` into a normalized [`LookupResult`].
pub fn parse_lookup_response(
    provider: Provider,
    ip: &str,
    status: u16,
    body: &str,
    error: Option<&str>,
) -> Result<LookupResult, ProviderError> {
    if let Some(err) = error {
        return Err(ProviderError {
            kind: ProviderErrorKind::Transport,
            message: format!("{} request failed: {err}", provider.as_str()),
        });
    }
    if status == 0 {
        return Err(ProviderError {
            kind: ProviderErrorKind::Transport,
            message: format!("{} request failed with status 0", provider.as_str()),
        });
    }
    if !(200..300).contains(&status) {
        return Err(ProviderError {
            kind: ProviderErrorKind::HttpStatus(status),
            message: format!("{} returned HTTP {status}", provider.as_str()),
        });
    }

    let root: Value = serde_json::from_str(body).map_err(|err| ProviderError {
        kind: ProviderErrorKind::InvalidJson,
        message: format!("{} returned invalid JSON: {err}", provider.as_str()),
    })?;

    match provider {
        Provider::Proxycheck => parse_proxycheck_json(&root, ip),
        Provider::IpApi => parse_ip_api_json(&root),
    }
}

fn parse_proxycheck_json(root: &Value, ip: &str) -> Result<LookupResult, ProviderError> {
    let status = root
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !status.eq_ignore_ascii_case("ok") && !status.eq_ignore_ascii_case("warning") {
        let msg = root
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown provider error");
        return Err(ProviderError {
            kind: ProviderErrorKind::ApiError,
            message: format!("proxycheck returned status '{status}': {msg}"),
        });
    }

    let entry = root
        .get(ip)
        .and_then(Value::as_object)
        .or_else(|| {
            root.as_object().and_then(|map| {
                map.iter()
                    .find(|(k, v)| {
                        !matches!(k.as_str(), "status" | "message" | "node" | "query time")
                            && v.is_object()
                    })
                    .and_then(|(_, v)| v.as_object())
            })
        })
        .ok_or_else(|| ProviderError {
            kind: ProviderErrorKind::ApiError,
            message: format!("proxycheck response missing entry for {ip}"),
        })?;

    let proxy_flag = entry.get("proxy").and_then(Value::as_str).unwrap_or("no");
    let proxy_yes = proxy_flag.eq_ignore_ascii_case("yes");

    let raw_type = entry
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let country = entry
        .get("isocode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);

    let is_hosting = raw_type
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("hosting"));
    let is_vpn = proxy_yes && !is_hosting;

    let kind_label = raw_type.or_else(|| is_vpn.then(|| "Proxy".to_owned()));

    Ok(LookupResult {
        is_vpn,
        is_hosting,
        country,
        kind_label,
    })
}

fn parse_ip_api_json(root: &Value) -> Result<LookupResult, ProviderError> {
    let status = root
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !status.eq_ignore_ascii_case("success") {
        let msg = root
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown provider error");
        return Err(ProviderError {
            kind: ProviderErrorKind::ApiError,
            message: format!("ip-api returned status '{status}': {msg}"),
        });
    }

    let is_vpn = root.get("proxy").and_then(Value::as_bool).unwrap_or(false);
    let is_hosting = root
        .get("hosting")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let country = root
        .get("countryCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);

    let kind_label = match (is_vpn, is_hosting) {
        (true, true) => Some("VPN/Hosting".to_owned()),
        (true, false) => Some("VPN/Proxy".to_owned()),
        (false, true) => Some("Hosting".to_owned()),
        (false, false) => None,
    };

    Ok(LookupResult {
        is_vpn,
        is_hosting,
        country,
        kind_label,
    })
}

/// Evaluates whether a [`LookupResult`] should be allowed or blocked under `cfg`.
pub fn evaluate_decision(cfg: &Config, result: &LookupResult) -> Decision {
    if cfg.block_vpn && result.is_vpn {
        let reason = result
            .kind_label
            .clone()
            .unwrap_or_else(|| "VPN/Proxy".to_owned());
        return Decision::Block {
            kick_message: cfg.kick_message.clone(),
            reason,
        };
    }

    if cfg.block_hosting && result.is_hosting {
        return Decision::Block {
            kick_message: cfg.kick_message.clone(),
            reason: "Hosting/Datacenter".to_owned(),
        };
    }

    if let Some(cc) = result.country.as_deref() {
        let listed = cfg
            .countries
            .list
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case(cc));
        match cfg.countries.mode {
            CountryMode::Off => {}
            CountryMode::Allow if !listed => {
                return Decision::Block {
                    kick_message: cfg.country_message.clone(),
                    reason: format!("country {cc} not allowed"),
                };
            }
            CountryMode::Deny if listed => {
                return Decision::Block {
                    kick_message: cfg.country_message.clone(),
                    reason: format!("country {cc} blocked"),
                };
            }
            CountryMode::Allow | CountryMode::Deny => {}
        }
    }

    Decision::Allow
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CountriesConfig;

    #[test]
    fn builds_provider_urls() {
        assert_eq!(
            build_lookup_url(Provider::Proxycheck, "203.0.113.7", ""),
            "https://proxycheck.io/v2/203.0.113.7?vpn=1&asn=1"
        );
        assert_eq!(
            build_lookup_url(Provider::Proxycheck, "203.0.113.7", "abc+123"),
            "https://proxycheck.io/v2/203.0.113.7?vpn=1&asn=1&key=abc%2B123"
        );
        assert_eq!(
            build_lookup_url(Provider::IpApi, "203.0.113.7", "ignored"),
            "http://ip-api.com/json/203.0.113.7?fields=status,message,proxy,hosting,countryCode"
        );
    }

    #[test]
    fn parses_proxycheck_variants() {
        let vpn_body = r#"{
            "status": "ok",
            "203.0.113.7": {
                "asn": "AS12345",
                "isocode": "nl",
                "proxy": "yes",
                "type": "VPN"
            }
        }"#;
        let parsed =
            parse_lookup_response(Provider::Proxycheck, "203.0.113.7", 200, vpn_body, None)
                .unwrap();
        assert_eq!(
            parsed,
            LookupResult {
                is_vpn: true,
                is_hosting: false,
                country: Some("NL".to_owned()),
                kind_label: Some("VPN".to_owned()),
            }
        );

        let hosting_body = r#"{
            "status": "warning",
            "message": "rate warning",
            "198.51.100.5": {
                "isocode": "US",
                "proxy": "yes",
                "type": "Hosting"
            }
        }"#;
        let hosting = parse_lookup_response(
            Provider::Proxycheck,
            "198.51.100.5",
            200,
            hosting_body,
            None,
        )
        .unwrap();
        assert!(!hosting.is_vpn);
        assert!(hosting.is_hosting);
        assert_eq!(hosting.country.as_deref(), Some("US"));

        let clean_body = r#"{
            "status": "ok",
            "8.8.8.8": {
                "isocode": "US",
                "proxy": "no",
                "type": "Residential"
            }
        }"#;
        let clean =
            parse_lookup_response(Provider::Proxycheck, "8.8.8.8", 200, clean_body, None).unwrap();
        assert!(!clean.is_vpn);
        assert!(!clean.is_hosting);
        assert_eq!(clean.country.as_deref(), Some("US"));

        let denied_body = r#"{"status": "denied", "message": "Invalid API Key"}"#;
        let err = parse_lookup_response(Provider::Proxycheck, "8.8.8.8", 200, denied_body, None)
            .unwrap_err();
        assert_eq!(err.kind, ProviderErrorKind::ApiError);
    }

    #[test]
    fn parses_ip_api_variants_and_transport_errors() {
        let body = r#"{
            "status": "success",
            "countryCode": "de",
            "proxy": false,
            "hosting": true
        }"#;
        let parsed = parse_lookup_response(Provider::IpApi, "1.2.3.4", 200, body, None).unwrap();
        assert_eq!(
            parsed,
            LookupResult {
                is_vpn: false,
                is_hosting: true,
                country: Some("DE".to_owned()),
                kind_label: Some("Hosting".to_owned()),
            }
        );

        let fail_body = r#"{"status": "fail", "message": "reserved range"}"#;
        let api_err =
            parse_lookup_response(Provider::IpApi, "127.0.0.1", 200, fail_body, None).unwrap_err();
        assert_eq!(api_err.kind, ProviderErrorKind::ApiError);

        let net_err = parse_lookup_response(Provider::IpApi, "1.2.3.4", 0, "", Some("timed out"))
            .unwrap_err();
        assert_eq!(net_err.kind, ProviderErrorKind::Transport);

        let status_err =
            parse_lookup_response(Provider::IpApi, "1.2.3.4", 429, "rate limited", None)
                .unwrap_err();
        assert_eq!(status_err.kind, ProviderErrorKind::HttpStatus(429));

        let json_err =
            parse_lookup_response(Provider::IpApi, "1.2.3.4", 200, "{bad", None).unwrap_err();
        assert_eq!(json_err.kind, ProviderErrorKind::InvalidJson);
    }

    #[test]
    fn decision_rules_cover_vpn_hosting_and_countries() {
        let mut cfg = Config::default();

        let vpn = LookupResult {
            is_vpn: true,
            is_hosting: false,
            country: Some("US".to_owned()),
            kind_label: Some("VPN".to_owned()),
        };
        assert!(matches!(
            evaluate_decision(&cfg, &vpn),
            Decision::Block { .. }
        ));

        cfg.block_vpn = false;
        assert_eq!(evaluate_decision(&cfg, &vpn), Decision::Allow);

        let hosting = LookupResult {
            is_vpn: false,
            is_hosting: true,
            country: Some("US".to_owned()),
            kind_label: Some("Hosting".to_owned()),
        };
        assert!(matches!(
            evaluate_decision(&cfg, &hosting),
            Decision::Block { .. }
        ));

        cfg.block_hosting = false;
        assert_eq!(evaluate_decision(&cfg, &hosting), Decision::Allow);

        cfg.countries = CountriesConfig {
            mode: CountryMode::Allow,
            list: vec!["US".to_owned(), "CA".to_owned()],
        };
        assert_eq!(evaluate_decision(&cfg, &hosting), Decision::Allow);

        let non_allowed = LookupResult {
            is_vpn: false,
            is_hosting: false,
            country: Some("RU".to_owned()),
            kind_label: None,
        };
        assert!(matches!(
            evaluate_decision(&cfg, &non_allowed),
            Decision::Block { kick_message, .. } if kick_message == cfg.country_message
        ));

        cfg.countries = CountriesConfig {
            mode: CountryMode::Deny,
            list: vec!["ru".to_owned()],
        };
        assert!(matches!(
            evaluate_decision(&cfg, &non_allowed),
            Decision::Block { .. }
        ));
        assert_eq!(evaluate_decision(&cfg, &hosting), Decision::Allow);
    }
}
