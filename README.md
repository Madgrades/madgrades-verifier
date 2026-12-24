# madgrades-verifier

Checks that the grades [Madgrades](https://madgrades.com) shows are the
grades the UW-Madison Office of the Registrar published. It follows the
numbers from the Registrar's PDF grade reports, through the extracted CSVs
and the course database, to the pages on the live site, and fails a data
release when they disagree.

## What it checks

The checks and their thresholds live in [`verify.textproto`](verify.textproto).

1. **CSV gates.** Over every extracted section:
   - grade counts add up to each section's total;
   - GPAs match the Registrar's rounding;
   - each fall and spring term has the volume, subject coverage and
     campus-wide GPA you'd expect next to the terms around it.
2. **Database census.** Every CSV row is in `course-db.sqlite` exactly
   once, with the same section, grades, GPA and PDF page, and no other row
   is. A redacted row gives away no GPA or counts. Each linked row is on
   a course listed under its own subject and number that term. Nothing here
   checks who taught a section: the grade reports don't say.
3. **Primary-source audit.**
   - The grade count in each Registrar PDF's last-page Grand Total matches
     the extracted rows exactly, and its GPA and share of each letter fit
     them. Four PDFs print `#Name?` there: 1094 still has its count, and
     1064, 1072 and 1084 must be at most 1% below the University Total.
   - Every term has a PDF, and no fall or spring is missing between two.
   - A seeded, stratified sample of sections is checked against the PDFs:
     60 per era across 1996 to 2005, 2006 to 2015 and 2016 to 2026.
     That's 180 sections, enough to put the error rate under 2% with 95%
     confidence when none are wrong.
     This is turned off in `verify.textproto`, so no run does it today.
4. **Live canaries.**
   - A spread of course terms is fetched from a running site.
   - Each page's headline GPA, Sources calculation and Registrar PDF link
     must match the database.
   - Instructor, subject and semester pages are fetched too. Each headline
     GPA must match the database and its Sources result, and must carry a
     † link to the page's Sources.

Each run writes a Markdown and a JSON report. Each stage is passed, failed
or skipped:

- A stage is skipped when its input wasn't given, such as the PDF Grand
  Total check without `--pdf-dir`, or when `verify.textproto` turns it off.
  The report names it and says why.
- A skipped stage never counts as passed. The verdict line lists the passed
  stages apart from the skipped ones.
- A stage that ran but checked nothing fails. Examples: canaries that
  selected no course pages or no other pages, or
  an empty `--grades-dir`.
- With `--pdf-dir`, a term without its PDF fails.
- A canary redirected off `--site-url`, as from the beta to production,
  fails.
- With `--grades-dir`, the visual dual-coder, once enabled, fails the run if
  it can't run, for example without `GEMINI_API_KEY`. Without
  `--grades-dir`, it is skipped like the other CSV stages.

The run fails if any stage fails, if no stage passed, or if a stage named
with `--require` (repeatable, such as `--require site_canaries`) didn't
pass. The JSON report carries the verdict as `passed`.

## Running it

You need Rust (the version is pinned in `rust-toolchain.toml`) and Docker.

```sh
# Download the latest course-db.sqlite and the Registrar PDFs into
# ~/.cache/madgrades-verifier.
cargo xtask setup --grades-dir madgrades-course-data/clean/grades

# Boot api-v2 and site-v2 in Docker from pinned images and run every stage.
cargo xtask verify --grades-dir madgrades-course-data/clean/grades \
  --images-env <images.env> --out-md report.md --out-json report.json
```

`--images-env` names a file that pins `API_V2_IMAGE` and `SITE_V2_IMAGE`.
Use `--api-image` and `--site-image` to set the two images directly instead.

To run single stages against data you already have:

```sh
cargo run -- run --grades-dir madgrades-course-data/clean/grades \
  --sqlite-db course-db.sqlite --site-url http://127.0.0.1:8080
```

To check a live site against a release without the CSVs, leave out
`--grades-dir`; the CSV gates, census and PDF audits are then skipped.
`--site-cookie` sends a cookie with each page request. For example, the
beta's check cookie keeps the beta from redirecting requests to production:

```sh
cargo run -- run --sqlite-db course-db.sqlite --site-url https://beta.madgrades.com \
  --site-cookie madgrades_check=release-canary --require site_canaries
```

`cargo run -- run --help` lists the other options:
- `--pdf-dir` for the PDF audit;
- `--target-term` to audit one new semester;
- `--canary-count`.

## Developing

`cargo xtask ci` runs the same checks as CI: rustfmt, pedantic Clippy with
warnings as errors, and the tests. Commit messages follow
[CONTRIBUTING.md](CONTRIBUTING.md).

## Related

- [Madgrades/madgrades.com](https://github.com/Madgrades/madgrades.com),
  the site.
- [Madgrades/api.madgrades.com](https://github.com/Madgrades/api.madgrades.com),
  the API.
- [Madgrades/madgrades-course-data](https://github.com/Madgrades/madgrades-course-data),
  the Registrar PDFs and the CSVs extracted from them.
- [Madgrades/madgrades-course-db](https://github.com/Madgrades/madgrades-course-db),
  which builds the course database it checks.

## License

[MIT](LICENSE)
