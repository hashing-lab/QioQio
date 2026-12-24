//! Commercial and self-hosted JSON search providers:
//! Tavily, Brave Search, Exa, SearXNG, and Custom JSON HTTP templates.

use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

use super::{SearchHit, SearchOutcome, SearchProvider, SearchQuery, WebResearchRuntimeConfig};

/// Tavily Search API (`POST <base>/search`).
pub struct TavilyProvider;

#[async_trait]
impl SearchProvider for TavilyProvider {
    fn id(&self) -> &'static str {
        "tavily"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.tavily_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let api_key = rt
            .tavily_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "TAVILY_API_KEY not configured".to_owned())?;

        let mut payload = json!({
            "api_key": api_key,
            "query": query.query.trim(),
            "max_results": query.max_results.clamp(1, 20),
            "include_raw_content": query.need_content,
        });
        if !query.domains.is_empty() {
            payload["include_domains"] = json!(query.domains);
        }
        if let Some(days) = query.recency_days {
            payload["days"] = json!(days);
        }

        let endpoint = format!("{}/search", rt.tavily_base_url.trim_end_matches('/'));
        let client = rt.build_api_client()?;
        let resp = client
            .post(&endpoint)
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Tavily request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Tavily read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("Tavily HTTP {}: {}", status.as_u16(), clip(&body)));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Tavily invalid JSON: {e}"))?;
        let results = parsed
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::with_capacity(results.len());
        for (idx, item) in results.iter().enumerate() {
            let Some(url) = item.get("url").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if url.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                rank: idx + 1,
                title: str_field(item, "title").unwrap_or_else(|| url.to_owned()),
                url: url.to_owned(),
                snippet: str_field(item, "content").unwrap_or_default(),
                summary: None,
                content: str_field(item, "raw_content"),
                published_at: str_field(item, "published_date"),
                provider: "tavily".to_owned(),
                score: item.get("score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "tavily".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Brave Web Search API (`GET <base>/res/v1/web/search`).
pub struct BraveProvider;

#[async_trait]
impl SearchProvider for BraveProvider {
    fn id(&self) -> &'static str {
        "brave"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.brave_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let api_key = rt
            .brave_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "BRAVE_API_KEY not configured".to_owned())?;

        let mut url = Url::parse(&format!(
            "{}/res/v1/web/search",
            rt.brave_base_url.trim_end_matches('/')
        ))
        .map_err(|e| format!("invalid Brave base URL: {e}"))?;
        let count = query.max_results.clamp(1, 20).to_string();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query.query.trim());
            pairs.append_pair("count", &count);
        }

        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .header("X-Subscription-Token", api_key)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Brave request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Brave read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("Brave HTTP {}: {}", status.as_u16(), clip(&body)));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Brave invalid JSON: {e}"))?;
        let results = parsed
            .pointer("/web/results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::with_capacity(results.len());
        for (idx, item) in results.iter().enumerate() {
            let Some(u) = item.get("url").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if u.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                rank: idx + 1,
                title: str_field(item, "title").unwrap_or_else(|| u.to_owned()),
                url: u.to_owned(),
                snippet: str_field(item, "description").unwrap_or_default(),
                summary: None,
                content: None,
                published_at: str_field(item, "age").or_else(|| str_field(item, "page_age")),
                provider: "brave".to_owned(),
                score: None,
            });
        }
        Ok(SearchOutcome {
            provider: "brave".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Exa Search API (`POST <base>/search`).
pub struct ExaProvider;

#[async_trait]
impl SearchProvider for ExaProvider {
    fn id(&self) -> &'static str {
        "exa"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.exa_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let api_key = rt
            .exa_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "EXA_API_KEY not configured".to_owned())?;

        let mut payload = json!({
            "query": query.query.trim(),
            "numResults": query.max_results.clamp(1, 25),
            "contents": {
                "text": query.need_content,
                "highlights": true,
            }
        });
        if !query.domains.is_empty() {
            payload["includeDomains"] = json!(query.domains);
        }

        let endpoint = format!("{}/search", rt.exa_base_url.trim_end_matches('/'));
        let client = rt.build_api_client()?;
        let resp = client
            .post(&endpoint)
            .header("x-api-key", api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Exa request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Exa read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("Exa HTTP {}: {}", status.as_u16(), clip(&body)));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Exa invalid JSON: {e}"))?;
        let results = parsed
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::with_capacity(results.len());
        for (idx, item) in results.iter().enumerate() {
            let Some(u) = item.get("url").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if u.is_empty() {
                continue;
            }
            let highlights = item
                .get("highlights")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ... ")
                })
                .filter(|s| !s.is_empty());
            let content = str_field(item, "text");
            let snippet = highlights
                .or_else(|| content.as_ref().map(|c| c.chars().take(280).collect()))
                .unwrap_or_default();
            hits.push(SearchHit {
                rank: idx + 1,
                title: str_field(item, "title").unwrap_or_else(|| u.to_owned()),
                url: u.to_owned(),
                snippet,
                summary: str_field(item, "summary"),
                content,
                published_at: str_field(item, "publishedDate"),
                provider: "exa".to_owned(),
                score: item.get("score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "exa".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Self-hosted SearXNG JSON API (`GET <base>/search?format=json&q=...`).
pub struct SearxngProvider;

#[async_trait]
impl SearchProvider for SearxngProvider {
    fn id(&self) -> &'static str {
        "searxng"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.searxng_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let base = rt
            .searxng_url
            .as_deref()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| "SEARXNG_URL not configured".to_owned())?;
        let endpoint = if base.trim_end_matches('/').ends_with("/search") {
            base.trim().to_owned()
        } else {
            format!("{}/search", base.trim_end_matches('/'))
        };
        let mut url =
            Url::parse(&endpoint).map_err(|e| format!("invalid SEARXNG_URL: {e}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("format", "json");
            pairs.append_pair("q", query.query.trim());
        }
        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("SearXNG request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("SearXNG read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("SearXNG HTTP {}: {}", status.as_u16(), clip(&body)));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("SearXNG invalid JSON: {e}"))?;
        let results = parsed
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::new();
        for item in results.iter().take(query.max_results.clamp(1, 50)) {
            let Some(u) = item.get("url").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if u.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                rank: hits.len() + 1,
                title: str_field(item, "title").unwrap_or_else(|| u.to_owned()),
                url: u.to_owned(),
                snippet: str_field(item, "content").unwrap_or_default(),
                summary: None,
                content: None,
                published_at: str_field(item, "publishedDate"),
                provider: "searxng".to_owned(),
                score: item.get("score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "searxng".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Custom enterprise/self-hosted HTTP JSON search adapter (`QIOQIO_CUSTOM_SEARCH_URL`).
pub struct CustomJsonSearchProvider;

#[async_trait]
impl SearchProvider for CustomJsonSearchProvider {
    fn id(&self) -> &'static str {
        "custom_json"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.custom_search_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let raw_url = rt
            .custom_search_url
            .as_deref()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| "QIOQIO_CUSTOM_SEARCH_URL not configured".to_owned())?;

        let client = rt.build_api_client()?;
        let mut req = client.post(raw_url.trim()).json(&json!({
            "query": query.query.trim(),
            "max_results": query.max_results.clamp(1, 50),
            "domains": query.domains,
        }));
        if let Some(key) = rt.custom_search_api_key.as_deref() {
            req = req.bearer_auth(key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("custom_json request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("custom_json read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "custom_json HTTP {}: {}",
                status.as_u16(),
                clip(&body)
            ));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("custom_json invalid JSON: {e}"))?;
        let results = parsed
            .get("results")
            .or_else(|| parsed.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::new();
        for item in results.iter().take(query.max_results.clamp(1, 50)) {
            let Some(u) = item
                .get("url")
                .or_else(|| item.get("link"))
                .and_then(Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            if u.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                rank: hits.len() + 1,
                title: str_field(item, "title").unwrap_or_else(|| u.to_owned()),
                url: u.to_owned(),
                snippet: str_field(item, "snippet")
                    .or_else(|| str_field(item, "description"))
                    .unwrap_or_default(),
                summary: str_field(item, "summary"),
                content: str_field(item, "content"),
                published_at: str_field(item, "published_at"),
                provider: "custom_json".to_owned(),
                score: item.get("score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "custom_json".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

fn str_field(obj: &Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn clip(raw: &str) -> String {
    raw.trim().chars().take(240).collect()
}
