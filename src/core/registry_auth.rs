use http_auth::parser::ChallengeParser;
use reqwest::{
    header::{HeaderMap, WWW_AUTHENTICATE},
    Url,
};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct RegistryToken {
    token: Option<String>,
    access_token: Option<String>,
    pub expires_in: Option<u64>,
}

impl RegistryToken {
    pub fn into_value(self) -> Option<String> {
        self.token
            .filter(|t| !t.is_empty())
            .or(self.access_token.filter(|t| !t.is_empty()))
    }
}

fn token_url(headers: &HeaderMap, scope: &str) -> Option<Url> {
    for header in headers.get_all(WWW_AUTHENTICATE) {
        let Ok(header) = header.to_str() else {
            continue;
        };
        for challenge in ChallengeParser::new(header).map_while(Result::ok) {
            if !challenge.scheme.eq_ignore_ascii_case("Bearer") {
                continue;
            }
            let param = |key: &str| {
                challenge
                    .params
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v.to_unescaped())
            };
            let mut url = Url::parse(&param("realm")?).ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            let service = param("service");
            let existing: Vec<_> = url
                .query_pairs()
                .filter(|(k, _)| k != "scope" && (k != "service" || service.is_none()))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let mut query = url.query_pairs_mut();
            query
                .clear()
                .extend_pairs(existing)
                .append_pair("scope", scope);
            if let Some(svc) = service {
                query.append_pair("service", &svc);
            }
            drop(query);
            return Some(url);
        }
    }
    None
}

pub(crate) async fn fetch(
    headers: &HeaderMap,
    scope: &str,
    ua: &str,
    origin: &str,
) -> Option<RegistryToken> {
    let origin = Url::parse(origin).ok()?;
    let url = token_url(headers, scope)?;
    super::network::validate(&url, Some(&origin)).ok()?;
    // Token endpoint may be a different public auth service. Its redirect
    // chain is validated too; no client or registry credentials are attached.
    let client =
        super::network::client(std::time::Duration::from_secs(15), Some(&origin), true).ok()?;
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, ua)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    serde_json::from_slice(
        &super::network::bounded_bytes(response, 64 * 1024)
            .await
            .ok()?,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn private_realm_is_rejected_before_network_access() {
        let mut headers = HeaderMap::new();
        headers.insert(
            WWW_AUTHENTICATE,
            r#"Bearer realm="http://127.0.0.1:1/token""#.parse().unwrap(),
        );
        assert!(fetch(
            &headers,
            "repository:a/b:pull",
            "test",
            "https://registry.example"
        )
        .await
        .is_none());
    }
    #[test]
    fn selects_bearer_and_preserves_query_fields() {
        let mut h = HeaderMap::new();
        h.append(WWW_AUTHENTICATE, "Basic realm=\"other\"".parse().unwrap());
        h.append(WWW_AUTHENTICATE, r#"bEaReR realm="https://registry.example/token?tenant=abc&scope=old",service="one,two&three""#.parse().unwrap());
        let url = token_url(&h, "repository:a/b:pull").unwrap();
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].1, "abc");
        assert_eq!(pairs[1].1, "repository:a/b:pull");
        assert_eq!(pairs[2].1, "one,two&three");
        assert!(token_url(&HeaderMap::new(), "scope").is_none());
    }
}
