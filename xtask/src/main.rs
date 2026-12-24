use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use sqlx::{Connection as _, SqliteConnection};
use tempfile::TempDir;
use tokio::{sync::Semaphore, task::JoinSet};

#[derive(Debug, Parser)]
#[command(name = "xtask", about = "Repo tooling for madgrades-verifier.")]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Run fmt check, pedantic clippy, and workspace tests.
    Ci,
    /// Download latest course-db.sqlite and Registrar PDFs into ~/.cache/madgrades-verifier.
    Setup {
        /// Path to `madgrades-course-data/clean/grades` (determines which term PDFs to fetch).
        #[arg(long)]
        grades_dir: Option<PathBuf>,
        /// Cache root directory (defaults to `~/.cache/madgrades-verifier`).
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Commit of Madgrades/madgrades-pdf-archive to fetch the PDFs from. PDFs already in
        /// the cache are kept, whatever commit they came from.
        #[arg(long, default_value = "main")]
        pdf_commit: String,
        /// Skip downloading Registrar PDFs (only ensure course-db.sqlite is present).
        #[arg(long, default_value_t = false)]
        skip_pdfs: bool,
    },
    /// Boot a hermetic Dockerized api-v2 + site-v2 stack and run the full verifier.
    Verify {
        /// Path to `madgrades-course-data/clean/grades`.
        #[arg(long)]
        grades_dir: Option<PathBuf>,
        /// Cache root directory (defaults to `~/.cache/madgrades-verifier`).
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Path to `Madgrades/dockerfiles/staging/images.env` for pinned images.
        #[arg(long)]
        images_env: Option<PathBuf>,
        /// Override `API_V2_IMAGE` digest/tag.
        #[arg(long)]
        api_image: Option<String>,
        /// Override `SITE_V2_IMAGE` digest/tag.
        #[arg(long)]
        site_image: Option<String>,
        /// Number of diverse SQLite-backed live canary course-terms to verify.
        #[arg(long, default_value_t = 20)]
        canary_count: usize,
        /// Optional Markdown report output path.
        #[arg(long)]
        out_md: Option<PathBuf>,
        /// Optional JSON report output path.
        #[arg(long)]
        out_json: Option<PathBuf>,
        /// A stage that must pass, passed on to the verifier's `--require`.
        #[arg(long = "require")]
        required: Vec<String>,
    },
}

/// RAII guard that removes ephemeral Docker containers and network on drop.
struct DockerGuard {
    site_name: String,
    api_name: String,
    net_name: String,
    _state_dir: TempDir,
}

impl Drop for DockerGuard {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.site_name, &self.api_name])
            .output();
        let _ = Command::new("docker")
            .args(["network", "rm", &self.net_name])
            .output();
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("xtask error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let repo_root = repo_root()?;
    let home = PathBuf::from(env::var("HOME").context("HOME not set")?);
    let default_grades = home.join("src/madgrades/madgrades-course-data/clean/grades");
    let default_cache = home.join(".cache/madgrades-verifier");

    match cli.command {
        Task::Ci => {
            run_checked("cargo", &["fmt", "--check"], &repo_root)?;
            run_checked(
                "cargo",
                &[
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ],
                &repo_root,
            )?;
            run_checked("cargo", &["test", "--workspace"], &repo_root)?;
            Ok(ExitCode::SUCCESS)
        }
        Task::Setup {
            grades_dir,
            cache_dir,
            pdf_commit,
            skip_pdfs,
        } => {
            let grades = grades_dir.unwrap_or(default_grades);
            let cache = cache_dir.unwrap_or(default_cache);
            run_setup(&grades, &cache, (!skip_pdfs).then_some(&pdf_commit)).await?;
            Ok(ExitCode::SUCCESS)
        }
        Task::Verify {
            grades_dir,
            cache_dir,
            images_env,
            api_image,
            site_image,
            canary_count,
            out_md,
            out_json,
            required,
        } => {
            let grades = grades_dir.unwrap_or(default_grades);
            let cache = cache_dir.unwrap_or(default_cache);
            let images_env_path = images_env
                .unwrap_or_else(|| home.join("src/madgrades/dockerfiles/staging/images.env"));
            let (api_img, site_img) = resolve_images(api_image, site_image, &images_env_path)?;
            run_verify(
                &repo_root,
                &grades,
                &cache,
                &api_img,
                &site_img,
                canary_count,
                out_md.as_deref(),
                out_json.as_deref(),
                &required,
            )
            .await
        }
    }
}

async fn run_setup(grades_dir: &Path, cache_dir: &Path, pdf_commit: Option<&String>) -> Result<()> {
    let db_dir = cache_dir.join("course-data/course-db");
    fs::create_dir_all(&db_dir)?;
    if newest_sqlite_file(&cache_dir.join("course-data")).is_err() {
        eprintln!("Fetching latest Madgrades/madgrades-course-db release...");
        let tag_out = Command::new("gh")
            .args([
                "release",
                "view",
                "-R",
                "Madgrades/madgrades-course-db",
                "--json",
                "tagName",
                "-q",
                ".tagName",
            ])
            .output()
            .context("querying latest course-db release via gh")?;
        if !tag_out.status.success() {
            bail!("gh release view failed");
        }
        let tag = String::from_utf8_lossy(&tag_out.stdout).trim().to_owned();
        run_checked(
            "gh",
            &[
                "release",
                "download",
                &tag,
                "-R",
                "Madgrades/madgrades-course-db",
                "-D",
                &db_dir.display().to_string(),
                "-p",
                "course-db.sqlite.gz",
            ],
            cache_dir,
        )?;
        let gz_path = db_dir.join("course-db.sqlite.gz");
        let out_sqlite = db_dir.join(format!("{tag}.sqlite"));
        let status = Command::new("sh")
            .args([
                "-c",
                &format!(
                    "gunzip -c '{}' > '{}' && rm -f '{}'",
                    gz_path.display(),
                    out_sqlite.display(),
                    gz_path.display()
                ),
            ])
            .status()?;
        if !status.success() {
            bail!("failed to decompress course-db.sqlite.gz");
        }
    }

    if let Some(commit) = pdf_commit {
        fetch_registrar_pdfs(grades_dir, &cache_dir.join("pdfs"), commit).await?;
    }
    Ok(())
}

/// Downloads each term's PDF, failing if any can't be.
async fn fetch_registrar_pdfs(grades_dir: &Path, pdf_dir: &Path, commit: &str) -> Result<()> {
    fs::create_dir_all(pdf_dir)?;
    let mut terms: Vec<String> = fs::read_dir(grades_dir)
        .with_context(|| format!("reading {}", grades_dir.display()))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("csv") {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
            } else {
                None
            }
        })
        .collect();
    terms.sort();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("madgrades-verifier/0.1")
        .build()?;
    let sem = Arc::new(Semaphore::new(8));
    let mut join_set = JoinSet::new();

    for term in terms {
        let dest = pdf_dir.join(format!("{term}.pdf"));
        if dest.is_file() {
            continue;
        }
        let client = client.clone();
        let sem = Arc::clone(&sem);
        let url = format!(
            "https://raw.githubusercontent.com/Madgrades/madgrades-pdf-archive/{commit}/grades/{term}-grades.pdf"
        );
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await?;
            let response = client.get(&url).send().await?.error_for_status()?;
            let bytes = response.bytes().await?;
            tokio::fs::write(&dest, bytes)
                .await
                .with_context(|| format!("writing {}", dest.display()))
        });
    }
    while let Some(fetched) = join_set.join_next().await {
        fetched??;
    }
    Ok(())
}

fn repo_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .context("xtask manifest has no parent directory")
}

fn resolve_images(
    api_override: Option<String>,
    site_override: Option<String>,
    images_env_path: &Path,
) -> Result<(String, String)> {
    let mut api = api_override.or_else(|| env::var("API_V2_IMAGE").ok());
    let mut site = site_override.or_else(|| env::var("SITE_V2_IMAGE").ok());
    if (api.is_none() || site.is_none()) && images_env_path.is_file() {
        let content = fs::read_to_string(images_env_path)
            .with_context(|| format!("reading {}", images_env_path.display()))?;
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("API_V2_IMAGE=")
                && api.is_none()
            {
                api = Some(val.trim().to_owned());
            } else if let Some(val) = line.strip_prefix("SITE_V2_IMAGE=")
                && site.is_none()
            {
                site = Some(val.trim().to_owned());
            }
        }
    }
    Ok((
        api.context("API_V2_IMAGE not set and not found in images.env")?,
        site.context("SITE_V2_IMAGE not set and not found in images.env")?,
    ))
}

fn run_checked(bin: &str, args: &[&str], cwd: &Path) -> Result<()> {
    let status = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("spawning {bin}"))?;
    if !status.success() {
        bail!("{bin} {} exited with {status}", args.join(" "));
    }
    Ok(())
}

fn docker_output(args: &[String]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .context("running docker")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("docker {} failed: {stderr}", args.join(" "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn current_user_spec() -> String {
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map_or_else(|| "1000".to_owned(), |s| s.trim().to_owned());
    let gid = Command::new("id")
        .arg("-g")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map_or_else(|| "1000".to_owned(), |s| s.trim().to_owned());
    format!("{uid}:{gid}")
}

struct HermeticStack {
    site_url: String,
    _guard: DockerGuard,
}

async fn boot_hermetic_stack(
    course_data_dir: &Path,
    api_image: &str,
    site_image: &str,
) -> Result<HermeticStack> {
    let pid = std::process::id();
    let net_name = format!("mg-verify-{pid}-net");
    let api_name = format!("mg-verify-{pid}-api");
    let site_name = format!("mg-verify-{pid}-site");
    let state_dir = TempDir::new().context("creating temp state dir")?;
    let state_path = state_dir.path().to_path_buf();

    fs::write(
        state_path.join("config.textproto"),
        "listen_address: \"0.0.0.0:8080\"\n\
         base_uri: \"http://api-v2:8080\"\n\
         api_db_path: \"/state/api.sqlite\"\n\
         trusted_proxy: true\n\
         course_data {\n\
           dir: \"/course-data\"\n\
           no_updates {}\n\
         }\n",
    )?;

    docker_output(&["network".into(), "create".into(), net_name.clone()])?;
    let guard = DockerGuard {
        site_name: site_name.clone(),
        api_name: api_name.clone(),
        net_name: net_name.clone(),
        _state_dir: state_dir,
    };

    let user_spec = current_user_spec();
    let state_mount = format!("{}:/state", state_path.display());
    let data_mount = format!("{}:/course-data:ro", course_data_dir.display());
    let site_key = create_unthrottled_site_key(
        &state_path,
        &user_spec,
        &state_mount,
        &data_mount,
        api_image,
    )
    .await?;

    docker_output(&[
        "run".into(),
        "-d".into(),
        "--rm".into(),
        "--name".into(),
        api_name,
        "--network".into(),
        net_name.clone(),
        "--network-alias".into(),
        "api-v2".into(),
        "--user".into(),
        user_spec,
        "-v".into(),
        state_mount,
        "-v".into(),
        data_mount,
        "-e".into(),
        "MADGRADES_CONFIG=/state/config.textproto".into(),
        api_image.into(),
    ])?;

    docker_output(&[
        "run".into(),
        "-d".into(),
        "--rm".into(),
        "--name".into(),
        site_name.clone(),
        "--network".into(),
        net_name,
        "-p".into(),
        "127.0.0.1::8080".into(),
        "-e".into(),
        "API_URL=http://api-v2:8080".into(),
        "-e".into(),
        "SITE_ORIGIN=http://127.0.0.1:18080".into(),
        "-e".into(),
        format!("SITE_KEY={site_key}"),
        "-e".into(),
        "TRUSTED_PROXY=false".into(),
        "-e".into(),
        "ANALYTICS=off".into(),
        site_image.into(),
    ])?;

    let port_line = docker_output(&["port".into(), site_name, "8080/tcp".into()])?;
    let port = port_line
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next())
        .context("failed to read published site-v2 port")?;
    let site_url = format!("http://127.0.0.1:{port}");
    wait_for_healthz(&site_url).await?;
    Ok(HermeticStack {
        site_url,
        _guard: guard,
    })
}

async fn create_unthrottled_site_key(
    state_path: &Path,
    user_spec: &str,
    state_mount: &str,
    data_mount: &str,
    api_image: &str,
) -> Result<String> {
    let key_out = docker_output(&[
        "run".into(),
        "--rm".into(),
        "--user".into(),
        user_spec.to_owned(),
        "-v".into(),
        state_mount.to_owned(),
        "-v".into(),
        data_mount.to_owned(),
        "-e".into(),
        "MADGRADES_CONFIG=/state/config.textproto".into(),
        api_image.to_owned(),
        "site-key".into(),
        "create".into(),
        "--origin".into(),
        "http://127.0.0.1:18080".into(),
    ])?;
    let site_key = key_out
        .lines()
        .last()
        .context("api-v2 site-key create produced no output")?
        .trim()
        .to_owned();

    let sqlite_url = format!("sqlite://{}", state_path.join("api.sqlite").display());
    let mut conn = SqliteConnection::connect(&sqlite_url)
        .await
        .context("opening ephemeral api.sqlite")?;
    sqlx::query(
        "UPDATE accounts SET rate_burst = 1000000, rate_per_second = 1000000 WHERE kind = 'site'",
    )
    .execute(&mut conn)
    .await
    .context("disabling rate limit on ephemeral api.sqlite")?;
    conn.close().await?;
    Ok(site_key)
}

async fn wait_for_healthz(site_url: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let health_url = format!("{site_url}/healthz");
    for _ in 0..40 {
        if let Ok(resp) = client.get(&health_url).send().await
            && resp.status().is_success()
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("hermetic site-v2 did not become healthy at {health_url}");
}

fn newest_sqlite_file(course_data_dir: &Path) -> Result<PathBuf> {
    let dir = course_data_dir.join("course-db");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("sqlite"))
        .collect();
    files.sort();
    files
        .pop()
        .with_context(|| format!("no *.sqlite file found in {}", dir.display()))
}

#[expect(
    clippy::too_many_arguments,
    reason = "orchestration entry point wiring CLI flags into Docker containers"
)]
async fn run_verify(
    repo_root: &Path,
    grades_dir: &Path,
    cache_dir: &Path,
    api_image: &str,
    site_image: &str,
    canary_count: usize,
    out_md: Option<&Path>,
    out_json: Option<&Path>,
    required: &[String],
) -> Result<ExitCode> {
    let course_data_dir = cache_dir.join("course-data");
    let sqlite_db = newest_sqlite_file(&course_data_dir)
        .context("run `cargo xtask setup` first to populate course-db.sqlite")?;
    let pdf_dir = cache_dir.join("pdfs");

    run_checked("cargo", &["build", "--release"], repo_root)?;
    let stack = boot_hermetic_stack(&course_data_dir, api_image, site_image).await?;

    let verifier_bin = repo_root.join("target/release/madgrades-verifier");
    let mut cmd = Command::new(&verifier_bin);
    cmd.args([
        "run",
        "--config",
        &repo_root.join("verify.textproto").display().to_string(),
        "--grades-dir",
        &grades_dir.display().to_string(),
        "--sqlite-db",
        &sqlite_db.display().to_string(),
        "--site-url",
        &stack.site_url,
        "--canary-count",
        &canary_count.to_string(),
    ]);
    if pdf_dir.is_dir() {
        cmd.arg("--pdf-dir").arg(&pdf_dir);
    }
    if let Some(md) = out_md {
        cmd.arg("--out-md").arg(md);
    }
    if let Some(json) = out_json {
        cmd.arg("--out-json").arg(json);
    }
    for stage in required {
        cmd.arg("--require").arg(stage);
    }
    let status = cmd.status().context("running madgrades-verifier")?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
