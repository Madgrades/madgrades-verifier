//! Fetches and parses live Madgrades canary course HTML pages to verify
//! cumulative hero GPA (`.numeral.big`), selected-term `#sources` MathML
//! equation results (`<mn class="math-result">` in the section the headline's
//! `data-sources` names), and exact Registrar PDF
//! page citation links (`/sources/pdf/<term>.pdf#page=<N>`). Instructor,
//! subject and semester pages are checked the same way for their headline
//! GPA, its `†` link and their `#sources` math.

use thiserror::Error;

use crate::domain::{
    parity::{SiteCourseObservation, SiteEntityObservation},
    types::Gpa,
};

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
    let rendered_gpa = headline_gpa(html);
    let mathml_gpa = sources_result(html);
    let pdf_hrefs = extract_pdf_hrefs(html);
    SiteCourseObservation {
        url,
        rendered_gpa,
        mathml_gpa,
        pdf_hrefs,
    }
}

/// The page's headline GPA: the first `numeral big` span, whatever scoped
/// classes or attributes follow (the site's `GpaValue` adds both).
fn headline_gpa(html: &str) -> Option<Gpa> {
    let idx = html.find(r#"class="numeral big"#)?;
    let rest = &html[idx..];
    let open_end = rest.find('>')?;
    let rest = &rest[open_end + 1..];
    let close = rest.find("</span>")?;
    rest[..close]
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|v| Gpa::new(v).ok())
}

/// Pure HTML parser for a rendered instructor, subject or semester page.
pub fn parse_entity_html(url: String, html: &str) -> SiteEntityObservation {
    let footnote = html
        .find(r#"class="gpa-footnote"#)
        .map(|idx| &html[idx..])
        .and_then(|rest| rest.find('>').map(|end| &rest[..end]));
    SiteEntityObservation {
        url,
        rendered_gpa: headline_gpa(html),
        mathml_gpa: sources_result(html),
        cites_headline: footnote.is_some_and(|tag| tag.contains(r##"href="#sources""##))
            && html.contains(r#"id="sources""#),
    }
}

/// The GPA the Sources section cites for the headline: the first
/// `math-result` in the section whose id the headline's `data-sources` names.
fn sources_result(html: &str) -> Option<Gpa> {
    let class = html.find(r#"class="numeral big"#)?;
    let tag = &html[html[..class].rfind('<')?..];
    let id = extract_between(&tag[..tag.find('>')?], r##"data-sources="#"##, "\"")?;
    let section = &html[html.find(&format!(r#"id="{id}""#))?..];
    extract_between(section, r#"class="math-result">"#, "</mn>")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .and_then(|v| Gpa::new(v).ok())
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
    let (final_url, html) = fetch_html(client, url).await?;
    Ok(parse_course_html(final_url, &html))
}

/// Fetches a live instructor, subject or semester page at `path`.
pub async fn fetch_entity_canary(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
) -> Result<SiteEntityObservation, SiteFetchError> {
    let url = format!("{}{path}", base_url.trim_end_matches('/'));
    let (final_url, html) = fetch_html(client, url).await?;
    Ok(parse_entity_html(final_url, &html))
}

/// GETs `url`, following redirects and retrying briefly on HTTP 429, and
/// returns the final URL and body.
async fn fetch_html(
    client: &reqwest::Client,
    url: String,
) -> Result<(String, String), SiteFetchError> {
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
        return Ok((final_url, html));
    }
    Err(SiteFetchError::Status { url, status: 429 })
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    #[gtest]
    fn parses_rendered_gpa_mathml_and_exact_pdf_page_href() {
        // The citation list's rows come first, newest term first; the
        // headline cites the selected term's section.
        let html = r##"
            <span class="numeral big astro-2fnx7xdh" data-sources="#sources-selection">3.36</span>
            <li id="gpa-term-1264"><mn class="math-result">3.90</mn></li>
            <section id="sources-selection"><mn class="math-result">3.41</mn></section>
            <a href="/sources/pdf/1264.pdf#page=12">Grade Report p. 12</a>
        "##;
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

    #[gtest]
    fn parses_an_entity_page_headline_and_its_dagger() {
        let html = r##"
            <div class="gpa-value gpa astro-2fnx7xdh">
              <span class="numeral big astro-2fnx7xdh" data-sources="#sources">3.27</span>
              <sup class="gpa-sup astro-2fnx7xdh"><a class="gpa-footnote astro-2fnx7xdh" href="#sources" aria-label="View GPA calculation and sources">†</a></sup>
            </div>
            <details id="sources"><mn class="math-result">3.27</mn></details>
        "##;
        let obs = parse_entity_html("https://beta.madgrades.com/subjects/266".to_owned(), html);
        expect_that!(obs.rendered_gpa.unwrap().get(), eq(3.27));
        expect_that!(obs.mathml_gpa.unwrap().get(), eq(3.27));
        expect_that!(obs.cites_headline, eq(true));
    }

    #[gtest]
    fn an_entity_page_without_a_dagger_does_not_cite_its_headline() {
        let html = r#"<span class="numeral big">3.27</span><details id="sources"></details>"#;
        let obs = parse_entity_html("https://beta.madgrades.com/subjects/266".to_owned(), html);
        expect_that!(obs.rendered_gpa.unwrap().get(), eq(3.27));
        expect_that!(obs.cites_headline, eq(false));
    }

    #[gtest]
    fn reads_data_sources_before_the_class() {
        let html = r##"<span data-sources="#s" class="numeral big">3.36</span>
            <section id="s"><mn class="math-result">3.36</mn></section>"##;
        let obs = parse_course_html("https://madgrades.com/courses/ixjw".to_owned(), html);
        expect_that!(obs.mathml_gpa.unwrap().get(), eq(3.36));
    }

    #[gtest]
    fn a_headline_without_a_sources_section_has_no_mathml_gpa() {
        let html = r#"<span class="numeral big">3.36</span><mn class="math-result">3.36</mn>"#;
        let obs = parse_course_html("https://madgrades.com/courses/ixjw".to_owned(), html);
        expect_that!(obs.mathml_gpa, none());
    }
}
