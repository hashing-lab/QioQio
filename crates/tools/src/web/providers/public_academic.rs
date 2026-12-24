//! Keyless public academic & reference fallback providers:
//! arXiv (Atom XML via `roxmltree`), OpenAlex, Crossref, and Wikipedia MediaWiki API.

use std::collections::BTreeSet;

use async_trait::async_trait;
use serde_json::Value;
use url::Url;

use super::{SearchHit, SearchOutcome, SearchProvider, SearchQuery, WebResearchRuntimeConfig};

/// arXiv Atom XML search (`GET <base>?search_query=all:...&max_results=...`).
pub struct ArxivProvider;

#[async_trait]
impl SearchProvider for ArxivProvider {
    fn id(&self) -> &'static str {
        "arxiv"
    }

    fn is_configured(&self, _rt: &WebResearchRuntimeConfig) -> bool {
        true
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let mut url =
            Url::parse(&rt.arxiv_api_url).map_err(|e| format!("invalid arXiv URL: {e}"))?;
        let count = query.max_results.clamp(1, 25).to_string();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("search_query", &format!("all:{}", query.query.trim()));
            pairs.append_pair("start", "0");
            pairs.append_pair("max_results", &count);
        }
        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("arXiv request failed: {e}"))?;
        let status = resp.status();
        let xml = resp
            .text()
            .await
            .map_err(|e| format!("arXiv response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("arXiv HTTP {}", status.as_u16()));
        }
        let hits = parse_arxiv_atom_xml(&xml)?;
        Ok(SearchOutcome {
            provider: "arxiv".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Parses an arXiv Atom XML feed using `roxmltree`.
pub fn parse_arxiv_atom_xml(xml: &str) -> Result<Vec<SearchHit>, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("invalid arXiv Atom XML: {e}"))?;
    let mut hits = Vec::new();
    for entry in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "entry")
    {
        let title = child_text(&entry, "title").unwrap_or_default();
        let summary = child_text(&entry, "summary").unwrap_or_default();
        let published = child_text(&entry, "published");
        let alt_link = entry
            .children()
            .find(|n| {
                n.is_element()
                    && n.tag_name().name() == "link"
                    && n.attribute("rel").is_none_or(|r| r == "alternate")
                    && n.attribute("href").is_some()
            })
            .and_then(|n| n.attribute("href"))
            .map(str::trim)
            .map(str::to_owned);
        let url = alt_link
            .or_else(|| child_text(&entry, "id"))
            .filter(|s| !s.is_empty());
        let Some(url) = url else {
            continue;
        };
        let clean_title = collapse_ws(&title);
        let clean_summary = collapse_ws(&summary);
        let snippet: String = clean_summary.chars().take(320).collect();
        hits.push(SearchHit {
            rank: hits.len() + 1,
            title: if clean_title.is_empty() {
                url.clone()
            } else {
                clean_title
            },
            url,
            snippet,
            summary: (!clean_summary.is_empty()).then_some(clean_summary),
            content: None,
            published_at: published.map(|s| s.trim().to_owned()),
            provider: "arxiv".to_owned(),
            score: None,
        });
    }
    Ok(hits)
}

fn child_text(parent: &roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
    parent
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == tag)
        .and_then(|n| n.text())
        .map(str::to_owned)
}

/// OpenAlex Works API (`GET <base>?search=...&per-page=...`).
pub struct OpenAlexProvider;

#[async_trait]
impl SearchProvider for OpenAlexProvider {
    fn id(&self) -> &'static str {
        "openalex"
    }

    fn is_configured(&self, _rt: &WebResearchRuntimeConfig) -> bool {
        true
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let mut url = Url::parse(&rt.openalex_api_url)
            .map_err(|e| format!("invalid OpenAlex URL: {e}"))?;
        let per_page = query.max_results.clamp(1, 25).to_string();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("search", query.query.trim());
            pairs.append_pair("per-page", &per_page);
        }
        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("OpenAlex request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("OpenAlex read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("OpenAlex HTTP {}", status.as_u16()));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("OpenAlex invalid JSON: {e}"))?;
        let results = parsed
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::new();
        for item in results {
            let link = item
                .pointer("/primary_location/landing_page_url")
                .and_then(Value::as_str)
                .or_else(|| item.get("doi").and_then(Value::as_str))
                .or_else(|| item.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(link) = link else {
                continue;
            };
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(link)
                .to_owned();
            let abstract_text = item
                .get("abstract_inverted_index")
                .and_then(reconstruct_inverted_abstract);
            let snippet = abstract_text
                .as_deref()
                .map(|s| s.chars().take(320).collect())
                .unwrap_or_default();
            hits.push(SearchHit {
                rank: hits.len() + 1,
                title,
                url: link.to_owned(),
                snippet,
                summary: abstract_text,
                content: None,
                published_at: item
                    .get("publication_date")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                provider: "openalex".to_owned(),
                score: item.get("relevance_score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "openalex".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

fn reconstruct_inverted_abstract(val: &Value) -> Option<String> {
    let map = val.as_object()?;
    let mut positioned: Vec<(usize, &str)> = Vec::new();
    for (word, positions) in map {
        if let Some(arr) = positions.as_array() {
            for pos in arr {
                if let Some(idx) = pos.as_u64() {
                    positioned.push((idx as usize, word.as_str()));
                }
            }
        }
    }
    if positioned.is_empty() {
        return None;
    }
    positioned.sort_by_key(|(idx, _)| *idx);
    let words: Vec<&str> = positioned.into_iter().take(180).map(|(_, w)| w).collect();
    Some(words.join(" "))
}

/// Crossref Works API (`GET <base>?query=...&rows=...`).
pub struct CrossrefProvider;

#[async_trait]
impl SearchProvider for CrossrefProvider {
    fn id(&self) -> &'static str {
        "crossref"
    }

    fn is_configured(&self, _rt: &WebResearchRuntimeConfig) -> bool {
        true
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let mut url = Url::parse(&rt.crossref_api_url)
            .map_err(|e| format!("invalid Crossref URL: {e}"))?;
        let rows = query.max_results.clamp(1, 20).to_string();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("query", query.query.trim());
            pairs.append_pair("rows", &rows);
        }
        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Crossref request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Crossref read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("Crossref HTTP {}", status.as_u16()));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Crossref invalid JSON: {e}"))?;
        let items = parsed
            .pointer("/message/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::new();
        for item in items {
            let link = item
                .get("URL")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(link) = link else {
                continue;
            };
            let title = item
                .get("title")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(link)
                .to_owned();
            let snippet = item
                .get("abstract")
                .and_then(Value::as_str)
                .map(strip_simple_tags)
                .unwrap_or_default();
            hits.push(SearchHit {
                rank: hits.len() + 1,
                title,
                url: link.to_owned(),
                snippet: snippet.chars().take(320).collect(),
                summary: None,
                content: None,
                published_at: item
                    .pointer("/created/date-time")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                provider: "crossref".to_owned(),
                score: item.get("score").and_then(Value::as_f64),
            });
        }
        Ok(SearchOutcome {
            provider: "crossref".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Wikipedia MediaWiki Search API (`GET <base>?action=query&list=search&format=json&srsearch=...`).
pub struct WikipediaProvider;

#[async_trait]
impl SearchProvider for WikipediaProvider {
    fn id(&self) -> &'static str {
        "wikipedia"
    }

    fn is_configured(&self, _rt: &WebResearchRuntimeConfig) -> bool {
        true
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let mut url = Url::parse(&rt.wikipedia_api_url)
            .map_err(|e| format!("invalid Wikipedia URL: {e}"))?;
        let limit = query.max_results.clamp(1, 20).to_string();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("action", "query");
            pairs.append_pair("list", "search");
            pairs.append_pair("format", "json");
            pairs.append_pair("srlimit", &limit);
            pairs.append_pair("srsearch", query.query.trim());
        }
        let client = rt.build_api_client()?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Wikipedia request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Wikipedia read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("Wikipedia HTTP {}", status.as_u16()));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Wikipedia invalid JSON: {e}"))?;
        let results = parsed
            .pointer("/query/search")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut hits = Vec::new();
        for item in results {
            let Some(title) = item.get("title").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if title.is_empty() {
                continue;
            }
            let slug = title.replace(' ', "_");
            let page_url = format!("https://en.wikipedia.org/wiki/{slug}");
            let snippet = item
                .get("snippet")
                .and_then(Value::as_str)
                .map(strip_simple_tags)
                .unwrap_or_default();
            hits.push(SearchHit {
                rank: hits.len() + 1,
                title: title.to_owned(),
                url: page_url,
                snippet,
                summary: None,
                content: None,
                published_at: item
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                provider: "wikipedia".to_owned(),
                score: None,
            });
        }
        Ok(SearchOutcome {
            provider: "wikipedia".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits,
            answer_summary: None,
            warnings: Vec::new(),
        })
    }
}

/// Composite keyless fallback querying arXiv, OpenAlex, Wikipedia, and Crossref.
pub struct PublicAcademicFallbackProvider;

#[async_trait]
impl SearchProvider for PublicAcademicFallbackProvider {
    fn id(&self) -> &'static str {
        "public_academic"
    }

    fn is_configured(&self, _rt: &WebResearchRuntimeConfig) -> bool {
        true
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let per_source = (query.max_results.max(4) / 2).clamp(2, 10);
        let sub_q = SearchQuery {
            max_results: per_source,
            ..query.clone()
        };

        let (arxiv, openalex, wiki, crossref) = tokio::join!(
            ArxivProvider.search(&sub_q, rt),
            OpenAlexProvider.search(&sub_q, rt),
            WikipediaProvider.search(&sub_q, rt),
            CrossrefProvider.search(&sub_q, rt),
        );

        let mut merged = Vec::new();
        let mut seen_urls = BTreeSet::new();
        let mut warnings = Vec::new();

        for (label, res) in [
            ("arxiv", arxiv),
            ("openalex", openalex),
            ("wikipedia", wiki),
            ("crossref", crossref),
        ] {
            match res {
                Ok(out) => {
                    for hit in out.hits {
                        if seen_urls.insert(hit.url.clone()) {
                            merged.push(hit);
                        }
                    }
                }
                Err(err) => warnings.push(format!("{label}: {err}")),
            }
        }

        if merged.is_empty() {
            return Err(format!(
                "all keyless public sources failed: {}",
                warnings.join("; ")
            ));
        }

        merged.truncate(query.max_results.clamp(1, 50));
        for (idx, hit) in merged.iter_mut().enumerate() {
            hit.rank = idx + 1;
        }
        Ok(SearchOutcome {
            provider: "public_academic".to_owned(),
            query_used: query.query.trim().to_owned(),
            hits: merged,
            answer_summary: None,
            warnings,
        })
    }
}

fn collapse_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_simple_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(&out)
}
