//! I/O edge adapters: CSV reader, live site HTML/MathML fetcher, and blind
//! visual dual-coder interface.

pub mod csv_grades;
pub mod pdf_grand_total;
pub mod site_html;
pub mod sqlite_census;
mod sqlite_rows;
pub mod visual;
