use http_auth::parser::ChallengeParser;
use reqwest::{
    header::{HeaderMap, WWW_AUTHENTICATE},
    Client, Url,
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
    client: &Client,
    headers: &HeaderMap,
    scope: &str,
    ua: &str,
) -> Option<RegistryToken> {
    client
        .get(token_url(headers, scope)?)
        .header(reqwest::header::USER_AGENT, ua)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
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
