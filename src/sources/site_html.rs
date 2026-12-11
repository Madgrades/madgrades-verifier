//! Fetches and parses live Madgrades canary course HTML pages to verify
//! cumulative hero GPA (`.numeral.big`), selected-term `#sources` MathML
//! equation results (`<mn class="sc-result">`), and exact Registrar PDF
//! page citation links (`/sources/pdf/<term>.pdf#page=<N>`).

use thiserror::Error;

use crate::domain::{parity::SiteCourseObservation, types::Gpa};

#[derive(Debug, Error)]
pub enum SiteFetchError {
    #[error("HTTP request failed for {url}: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("unexpected HTTP status {status} for {url}")]
    Status { url: String, status: u16 },
}

/// Builds the canonical course URL from a `course-db.sqlite` short `code`.
pub fn course_code_url(base_url: &str, course_code: &str, term_code: u16) -> String {
    format!(
        "{}/courses/{}?termCode={}",
        base_url.trim_end_matches('/'),
        course_code.trim(),
        term_code
    )
}

/// Pure HTML parser for a rendered Madgrades course page.
pub fn parse_course_html(url: String, html: &str) -> SiteCourseObservation {
    let rendered_gpa = extract_between(html, r#"class="numeral big">"#, "</span>")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .and_then(|v| Gpa::new(v).ok());
    let mathml_gpa = extract_between(html, r#"class="sc-result">"#, "</mn>")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .and_then(|v| Gpa::new(v).ok());
    let pdf_hrefs = extract_pdf_hrefs(html);
    SiteCourseObservation {
        url,
        rendered_gpa,
        mathml_gpa,
        pdf_hrefs,
    }
}

fn extract_between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let idx = haystack.find(start)?;
    let rest = &haystack[idx + start.len()..];
    let end_idx = rest.find(end)?;
    Some(&rest[..end_idx])
}

fn extract_pdf_hrefs(html: &str) -> Vec<String> {
    let needle = r#"href="/sources/pdf/"#;
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find(needle) {
        let after = &rest[idx + 6..]; // starts with "/sources/pdf/"
        if let Some(end) = after.find('"') {
            out.push(after[..end].to_owned());
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

/// Fetches a live canary course page from `base_url` (following redirects),
/// retrying briefly on HTTP 429 rate-limit responses.
pub async fn fetch_course_canary(
    client: &reqwest::Client,
    base_url: &str,
    course_code: &str,
    term_code: u16,
) -> Result<SiteCourseObservation, SiteFetchError> {
    let url = course_code_url(base_url, course_code, term_code);
    for attempt in 0_u32..3 {
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|source| SiteFetchError::Http {
                url: url.clone(),
                source,
            })?;
        let status = resp.status();
        if status.as_u16() == 429 && attempt < 2 {
            let wait_secs = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(2_u64.pow(attempt + 1))
                .min(10);
            tokio::time::sleep(std::time::Duration::from_secs(wait_secs)).await;
            continue;
        }
        if !status.is_success() {
            return Err(SiteFetchError::Status {
                url,
                status: status.as_u16(),
            });
        }
        let final_url = resp.url().to_string();
        let html = resp.text().await.map_err(|source| SiteFetchError::Http {
            url: final_url.clone(),
            source,
        })?;
        return Ok(parse_course_html(final_url, &html));
    }
    Err(SiteFetchError::Status { url, status: 429 })
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    #[gtest]
    fn parses_rendered_gpa_mathml_and_exact_pdf_page_href() {
        let html = r#"
            <span class="numeral big">3.36</span>
            <mn class="sc-result">3.41</mn>
            <a href="/sources/pdf/1264.pdf#page=12">Grade Report p. 12</a>
        "#;
        let obs = parse_course_html(
            "https://staging.madgrades.com/courses/ixjw".to_owned(),
            html,
        );
        expect_that!(obs.rendered_gpa.unwrap().get(), eq(3.36));
        expect_that!(obs.mathml_gpa.unwrap().get(), eq(3.41));
        expect_that!(
            obs.pdf_hrefs,
            eq(&vec!["/sources/pdf/1264.pdf#page=12".to_owned()])
        );
    }
}
