//! Pluggable blind visual dual-coder edge interface.
//!
//! - `FixtureVisualDualCoder`: hermetic fixture-backed implementation for
//!   deterministic unit and integration tests (zero network or paid API calls).
//! - `GeminiVisualDualCoder`: production blind PDF-to-PNG + Gemini vision API
//!   adapter. Includes the exact section number in the prompt, extracts both
//!   `gpa` and `total_grades`, and returns `VisualReadOutcome::NotFoundOnPage`
//!   or `VisualReadOutcome::ProviderError` instead of silently dropping failures.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Deserialize;
use serde_json::json;
use thiserror::Error;

use crate::domain::{
    parity::VisualReadOutcome,
    types::{Gpa, PdfPage, TermCode},
};

#[derive(Debug, Error)]
pub enum VisualError {
    #[error("PDF file for term {term_code} not found under {}", dir.display())]
    PdfNotFound { term_code: u16, dir: PathBuf },
    #[error("pdftoppm failed for {} page {page}: {detail}", pdf_path.display())]
    PdfRender {
        pdf_path: PathBuf,
        page: u32,
        detail: String,
    },
    #[error("HTTP request to vision provider failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("failed to parse vision provider JSON: {0}")]
    Parse(String),
}

pub type VisualFuture<'a> = Pin<Box<dyn Future<Output = Option<VisualReadOutcome>> + Send + 'a>>;

/// Blind visual reader that inspects a raw Registrar PDF page image without
/// seeing extracted CSV or rendered HTML.
pub trait VisualDualCoder: Send + Sync {
    fn read_section<'a>(
        &'a self,
        term_code: TermCode,
        pdf_page: PdfPage,
        subject_and_number: &'a str,
        section: &'a str,
    ) -> VisualFuture<'a>;
}

/// Hermetic fixture-backed dual-coder for deterministic unit and integration tests.
#[derive(Default)]
pub struct FixtureVisualDualCoder {
    entries: HashMap<(u16, u32, String, String), VisualReadOutcome>,
}

impl FixtureVisualDualCoder {
    pub fn insert(
        &mut self,
        term_code: TermCode,
        pdf_page: PdfPage,
        subject_and_number: impl Into<String>,
        section: impl Into<String>,
        outcome: VisualReadOutcome,
    ) {
        self.entries.insert(
            (
                term_code.raw(),
                pdf_page.get(),
                subject_and_number.into(),
                section.into(),
            ),
            outcome,
        );
    }
}

impl VisualDualCoder for FixtureVisualDualCoder {
    fn read_section<'a>(
        &'a self,
        term_code: TermCode,
        pdf_page: PdfPage,
        subject_and_number: &'a str,
        section: &'a str,
    ) -> VisualFuture<'a> {
        let found = self
            .entries
            .get(&(
                term_code.raw(),
                pdf_page.get(),
                subject_and_number.to_owned(),
                section.to_owned(),
            ))
            .cloned();
        Box::pin(async move { found })
    }
}

/// Production Gemini blind vision dual-coder.
pub struct GeminiVisualDualCoder {
    client: reqwest::Client,
    api_key: String,
    model: String,
    pdf_dir: PathBuf,
    max_pages: usize,
    pages_used: AtomicUsize,
}

impl GeminiVisualDualCoder {
    pub fn new(
        api_key: String,
        model: String,
        pdf_dir: PathBuf,
        max_pages: usize,
    ) -> Result<Self, VisualError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("madgrades-verifier/0.1")
            .build()?;
        Ok(Self {
            client,
            api_key,
            model,
            pdf_dir,
            max_pages,
            pages_used: AtomicUsize::new(0),
        })
    }

    async fn read_section_inner(
        &self,
        term_code: TermCode,
        pdf_page: PdfPage,
        subject_and_number: &str,
        section: &str,
    ) -> Result<VisualReadOutcome, VisualError> {
        let pdf_path = locate_term_pdf(&self.pdf_dir, term_code)?;
        let png_bytes = render_pdf_page_png(&pdf_path, pdf_page)?;
        let payload = build_gemini_request(subject_and_number, section, &png_bytes);
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
            self.model
        );
        let response = self
            .client
            .post(url)
            .header("x-goog-api-key", &self.api_key)
            .json(&payload)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;

        parse_gemini_response(&response, pdf_page)
    }
}

impl VisualDualCoder for GeminiVisualDualCoder {
    fn read_section<'a>(
        &'a self,
        term_code: TermCode,
        pdf_page: PdfPage,
        subject_and_number: &'a str,
        section: &'a str,
    ) -> VisualFuture<'a> {
        Box::pin(async move {
            let used = self.pages_used.fetch_add(1, Ordering::Relaxed);
            if used >= self.max_pages {
                return None;
            }
            match self
                .read_section_inner(term_code, pdf_page, subject_and_number, section)
                .await
            {
                Ok(outcome) => Some(outcome),
                Err(err) => Some(VisualReadOutcome::ProviderError {
                    pdf_page,
                    detail: err.to_string(),
                }),
            }
        })
    }
}

fn locate_term_pdf(pdf_dir: &Path, term_code: TermCode) -> Result<PathBuf, VisualError> {
    let raw = term_code.raw();
    let candidates = [
        pdf_dir.join(format!("{raw}-PDGR.pdf")),
        pdf_dir.join(format!("{raw}.pdf")),
        pdf_dir.join(format!("grades-{raw}.pdf")),
    ];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| VisualError::PdfNotFound {
            term_code: raw,
            dir: pdf_dir.to_path_buf(),
        })
}

fn render_pdf_page_png(pdf_path: &Path, page: PdfPage) -> Result<Vec<u8>, VisualError> {
    let page_str = page.get().to_string();
    let output = Command::new("pdftoppm")
        .args([
            "-png",
            "-r",
            "150",
            "-singlefile",
            "-f",
            &page_str,
            "-l",
            &page_str,
        ])
        .arg(pdf_path)
        .output()
        .map_err(|err| VisualError::PdfRender {
            pdf_path: pdf_path.to_path_buf(),
            page: page.get(),
            detail: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(VisualError::PdfRender {
            pdf_path: pdf_path.to_path_buf(),
            page: page.get(),
            detail: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output.stdout)
}

/// Builds the blind Gemini `generateContent` JSON request body.
pub fn build_gemini_request(
    subject_and_number: &str,
    section: &str,
    png_bytes: &[u8],
) -> serde_json::Value {
    let prompt = format!(
        "You are reading a UW-Madison Registrar grade distribution PDF page. \
         Locate the row for course '{subject_and_number}', section '{section}'. \
         Return strictly JSON with keys: \
         \"found\" (boolean), \"gpa\" (number or null, the printed Avg GPA), \
         \"total_grades\" (integer or null, the printed total grade count). \
         If the section is not on this page or is redacted (***), set found=false or null fields."
    );
    json!({
        "contents": [{
            "parts": [
                { "text": prompt },
                {
                    "inline_data": {
                        "mime_type": "image/png",
                        "data": BASE64.encode(png_bytes),
                    }
                }
            ]
        }],
        "generationConfig": {
            "temperature": 0.0,
            "responseMimeType": "application/json"
        }
    })
}

#[derive(Deserialize)]
struct GeminiEnvelope {
    candidates: Vec<GeminiCandidate>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    content: GeminiContent,
}

#[derive(Deserialize)]
struct GeminiContent {
    parts: Vec<GeminiPart>,
}

#[derive(Deserialize)]
struct GeminiPart {
    text: Option<String>,
}

#[derive(Deserialize)]
struct BlindReading {
    found: bool,
    gpa: Option<f64>,
    total_grades: Option<u32>,
}

/// Parses a Gemini `generateContent` JSON envelope into a `VisualReadOutcome`.
pub fn parse_gemini_response(
    body: &str,
    pdf_page: PdfPage,
) -> Result<VisualReadOutcome, VisualError> {
    let env: GeminiEnvelope =
        serde_json::from_str(body).map_err(|err| VisualError::Parse(err.to_string()))?;
    let text = env
        .candidates
        .first()
        .and_then(|c| c.content.parts.first())
        .and_then(|p| p.text.as_deref())
        .ok_or_else(|| VisualError::Parse("missing candidate text part".to_owned()))?;
    let reading: BlindReading =
        serde_json::from_str(text).map_err(|err| VisualError::Parse(err.to_string()))?;
    if !reading.found {
        return Ok(VisualReadOutcome::NotFoundOnPage { pdf_page });
    }
    let visual_gpa = match reading.gpa {
        Some(raw) => Some(Gpa::new(raw).map_err(|err| VisualError::Parse(err.to_string()))?),
        None => None,
    };
    Ok(VisualReadOutcome::Read {
        pdf_page,
        visual_gpa,
        visual_total_grades: reading.total_grades,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blind_gemini_json_observation() {
        let body = r#"{
            "candidates": [{
                "content": {
                    "parts": [{
                        "text": "{\"found\":true,\"gpa\":3.274,\"total_grades\":517}"
                    }]
                }
            }]
        }"#;
        let page = PdfPage::new(12).unwrap();
        let outcome = parse_gemini_response(body, page).unwrap();
        assert_eq!(
            outcome,
            VisualReadOutcome::Read {
                pdf_page: page,
                visual_gpa: Some(Gpa::new(3.274).unwrap()),
                visual_total_grades: Some(517),
            }
        );
    }

    #[test]
    fn flags_not_found_instead_of_dropping() {
        let body = r#"{
            "candidates": [{
                "content": {
                    "parts": [{
                        "text": "{\"found\":false,\"gpa\":null,\"total_grades\":null}"
                    }]
                }
            }]
        }"#;
        let page = PdfPage::new(12).unwrap();
        let outcome = parse_gemini_response(body, page).unwrap();
        assert_eq!(
            outcome,
            VisualReadOutcome::NotFoundOnPage { pdf_page: page }
        );
    }

    #[test]
    fn builds_blind_request_with_section_and_without_ground_truth() {
        let req = build_gemini_request("COMP SCI 300", "001", b"fake-png-bytes");
        let serialized = req.to_string();
        assert!(serialized.contains("COMP SCI 300"));
        assert!(serialized.contains("section '001'"));
        assert!(serialized.contains("image/png"));
        assert!(serialized.contains("application/json"));
    }
}
