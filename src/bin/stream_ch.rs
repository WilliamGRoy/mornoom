use anyhow::{Context, Result};
use chrono::NaiveDate;
use clap::Parser;
use futures_util::StreamExt;
use mornoom::normalize_uk_company_number;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser, Debug, Clone)]
#[command(about = "mornoom Companies House streaming ingest worker (live HTTP NDJSON or local replay)")]
struct Args {
    /// PostgreSQL 18 connection string
    #[arg(
        long,
        env = "DATABASE_URL",
        default_value = "postgres://mornoom_dev:devpassword@127.0.0.1:5432/mornoom"
    )]
    database_url: String,

    /// Base URL for mornoom_api internal delta endpoint
    #[arg(long, env = "MORNOOM_API_URL", default_value = "http://127.0.0.1:8080")]
    api_base_url: String,

    /// Optional shared secret for mornoom_api /api/v1/internal/* routes
    #[arg(long, env = "INTERNAL_API_TOKEN")]
    internal_api_token: Option<String>,

    /// Companies House Streaming API key (HTTP Basic Auth username with empty password)
    #[arg(long, env = "CH_STREAM_API_KEY")]
    ch_api_key: Option<String>,

    /// Base URL for the Companies House Streaming API
    #[arg(
        long,
        env = "CH_STREAM_BASE_URL",
        default_value = "https://stream.companieshouse.gov.uk"
    )]
    ch_stream_base_url: String,

    /// Comma-separated stream names to consume in live mode
    #[arg(
        long,
        env = "CH_STREAMS",
        default_value = "disqualified-officers,insolvency-cases,persons-with-significant-control"
    )]
    streams: String,

    /// Local NDJSON file of Companies House envelopes to replay (runs once and exits; no API key required)
    #[arg(long)]
    replay_ndjson: Option<PathBuf>,

    /// Stream name used for checkpointing when running --replay-ndjson
    #[arg(long, default_value = "local-replay")]
    replay_stream_name: String,
}

#[derive(Debug, Deserialize)]
struct ChEventMeta {
    timepoint: i64,
    #[serde(rename = "type")]
    event_type: String,
    #[allow(dead_code)]
    published_at: Option<String>,
}

/// Standard Companies House Streaming API envelope.
/// `data` is optional because `deleted` events may omit it.
#[derive(Debug, Deserialize)]
struct ChStreamEnvelope {
    event: ChEventMeta,
    resource_id: Option<String>,
    resource_kind: String,
    resource_uri: Option<String>,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeltaFlagPayload<'a> {
    node_id: u32,
    flag: &'a str,
    enabled: bool,
    reason: String,
}

#[derive(Clone)]
struct WorkerCtx {
    db: PgPool,
    http: Client,
    api_base_url: String,
    internal_api_token: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let db = PgPoolOptions::new()
        .max_connections(6)
        .connect(&args.database_url)
        .await
        .context("connecting stream_ch to PostgreSQL 18")?;

    // Separate short-timeout client for internal mornoom_api calls
    let api_http = Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building internal HTTP client")?;

    let ctx = WorkerCtx {
        db,
        http: api_http,
        api_base_url: args.api_base_url.trim_end_matches('/').to_string(),
        internal_api_token: args.internal_api_token.clone(),
    };

    if let Some(ref replay_path) = args.replay_ndjson {
        return run_local_replay(&ctx, replay_path, &args.replay_stream_name).await;
    }

    let api_key = args.ch_api_key.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "CH_STREAM_API_KEY (or --ch-api-key) is required for live mode; pass --replay-ndjson <file> for local testing"
        )
    })?;

    // Streaming client must NOT set a global request timeout (connections stay open up to 24h)
    let stream_http = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .context("building streaming HTTP client")?;

    let stream_names: Vec<String> = args
        .streams
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if stream_names.is_empty() {
        anyhow::bail!("no streams specified in --streams");
    }

    let mut handles = Vec::with_capacity(stream_names.len());
    for stream_name in stream_names {
        let ctx_clone = ctx.clone();
        let http_clone = stream_http.clone();
        let base_url = args.ch_stream_base_url.trim_end_matches('/').to_string();
        let key_clone = api_key.clone();

        handles.push(tokio::spawn(async move {
            run_live_stream_loop(ctx_clone, http_clone, base_url, key_clone, stream_name).await;
        }));
    }

    println!("stream_ch live workers running. Press Ctrl+C to stop.");
    tokio::signal::ctrl_c().await?;
    println!("Shutting down stream_ch...");
    for h in handles {
        h.abort();
    }
    Ok(())
}

async fn run_local_replay(ctx: &WorkerCtx, path: &PathBuf, stream_name: &str) -> Result<()> {
    let file = File::open(path)
        .with_context(|| format!("opening replay NDJSON at {}", path.display()))?;
    let reader = BufReader::new(file);

    let mut processed = 0u64;
    let mut applied = 0u64;

    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let env: ChStreamEnvelope = serde_json::from_str(trimmed)
            .with_context(|| format!("parsing NDJSON line {}", idx + 1))?;

        let did_apply = process_envelope(ctx, stream_name, &env).await?;
        save_checkpoint(&ctx.db, stream_name, env.event.timepoint, "replaying", None).await?;
        processed += 1;
        if did_apply {
            applied += 1;
        }
    }

    println!(
        "[stream_ch replay done] file={} | processed={} | mutations_applied={}",
        path.display(),
        processed,
        applied
    );
    Ok(())
}

async fn run_live_stream_loop(
    ctx: WorkerCtx,
    stream_http: Client,
    base_url: String,
    api_key: String,
    stream_name: String,
) {
    let mut backoff_secs = 2u64;

    loop {
        let last_tp = match load_checkpoint(&ctx.db, &stream_name).await {
            Ok(tp) => tp,
            Err(e) => {
                eprintln!("[{stream_name}] failed to load checkpoint: {e}");
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }
        };

        let url = match last_tp {
            Some(tp) => format!("{base_url}/{stream_name}?timepoint={}", tp + 1),
            None => format!("{base_url}/{stream_name}"),
        };

        println!("[{stream_name}] connecting -> {url}");
        let resp = match stream_http
            .get(&url)
            .basic_auth(&api_key, Some(""))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("connect error: {e}");
                eprintln!("[{stream_name}] {msg}; retrying in {backoff_secs}s");
                let _ = mark_stream_status(&ctx.db, &stream_name, "reconnecting", Some(&msg)).await;
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }
        };

        match resp.status() {
            StatusCode::OK => {
                backoff_secs = 2;
                let _ = mark_stream_status(&ctx.db, &stream_name, "connected", None).await;
                let mut byte_stream = resp.bytes_stream();
                let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);

                while let Some(chunk_res) = byte_stream.next().await {
                    let chunk = match chunk_res {
                        Ok(c) => c,
                        Err(e) => {
                            eprintln!("[{stream_name}] stream read error: {e}");
                            break;
                        }
                    };
                    buf.extend_from_slice(&chunk);

                    while let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
                        let line_bytes: Vec<u8> = buf.drain(..=nl_pos).collect();
                        let line = String::from_utf8_lossy(&line_bytes);
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            // Companies House sends blank newline heartbeats
                            continue;
                        }

                        match serde_json::from_str::<ChStreamEnvelope>(trimmed) {
                            Ok(env) => {
                                let tp = env.event.timepoint;
                                match process_envelope(&ctx, &stream_name, &env).await {
                                    Ok(_) => {
                                        let _ = save_checkpoint(
                                            &ctx.db,
                                            &stream_name,
                                            tp,
                                            "connected",
                                            None,
                                        )
                                        .await;
                                    }
                                    Err(e) => {
                                        eprintln!("[{stream_name}] event tp={tp} error: {e}");
                                    }
                                }
                            }
                            Err(e) => {
                                eprintln!("[{stream_name}] JSON parse error: {e}");
                            }
                        }
                    }
                }

                eprintln!("[{stream_name}] stream closed (24h reset or EOF); reconnecting...");
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                // Stored timepoint fell outside CH retention buffer; reset cursor to live head
                let msg = "HTTP 416 Range Not Satisfiable — resetting stale timepoint to live head";
                eprintln!("[{stream_name}] {msg}");
                let _ = clear_stale_timepoint(&ctx.db, &stream_name, msg).await;
                backoff_secs = 2;
            }
            StatusCode::TOO_MANY_REQUESTS => {
                let msg = "HTTP 429 Too Many Requests";
                eprintln!("[{stream_name}] {msg}; backing off {backoff_secs}s");
                let _ = mark_stream_status(&ctx.db, &stream_name, "rate_limited", Some(msg)).await;
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(120);
            }
            status => {
                let msg = format!("HTTP {status}");
                eprintln!("[{stream_name}] unexpected {msg}; retrying in {backoff_secs}s");
                let _ = mark_stream_status(&ctx.db, &stream_name, "error", Some(&msg)).await;
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(60);
            }
        }
    }
}

async fn process_envelope(
    ctx: &WorkerCtx,
    stream_name: &str,
    env: &ChStreamEnvelope,
) -> Result<bool> {
    let is_deleted = env.event.event_type.eq_ignore_ascii_case("deleted");
    let kind = env.resource_kind.to_ascii_lowercase();

    // 1. Insolvency stream -> set/clear FLAG_INSOLVENT on matching company node
    if kind.contains("insolvency") {
        let Some(co_num) = extract_company_number(env) else {
            return Ok(false);
        };
        let node_id_opt: Option<i32> = sqlx::query_scalar(
            "SELECT node_id FROM companies WHERE company_number = $1",
        )
        .bind(&co_num)
        .fetch_optional(&ctx.db)
        .await?;

        let Some(node_id_i32) = node_id_opt else {
            return Ok(false);
        };
        let node_id = u32::try_from(node_id_i32)?;
        let reason = format!(
            "CH stream [{stream_name}] {} tp={} ({})",
            env.resource_kind, env.event.timepoint, co_num
        );
        post_delta_flag(ctx, node_id, "insolvent", !is_deleted, reason).await?;
        return Ok(true);
    }

    // 2. Disqualified officers stream -> match canonical_persons and set/clear FLAG_DISQUALIFIED
    if kind.contains("disqualified-officer") {
        let Some(data) = env.data.as_ref() else {
            return Ok(false);
        };
        let Some((display_name, dob_year, dob_month)) = extract_disqualified_person(data) else {
            return Ok(false);
        };

        let matched_ids: Vec<i32> = sqlx::query_scalar(
            "SELECT node_id FROM canonical_persons
             WHERE LOWER(display_name) = LOWER($1)
               AND ($2::smallint IS NULL OR dob_year IS NULL OR dob_year = $2)
               AND ($3::smallint IS NULL OR dob_month IS NULL OR dob_month = $3)
             LIMIT 5",
        )
        .bind(&display_name)
        .bind(dob_year)
        .bind(dob_month)
        .fetch_all(&ctx.db)
        .await?;

        if matched_ids.is_empty() {
            return Ok(false);
        }

        let reason = format!(
            "CH stream [{stream_name}] {} tp={} ({})",
            env.resource_kind, env.event.timepoint, display_name
        );
        for id in matched_ids {
            if let Ok(uid) = u32::try_from(id) {
                post_delta_flag(ctx, uid, "disqualified", !is_deleted, reason.clone()).await?;
            }
        }
        return Ok(true);
    }

    // 3. PSC stream -> keep ECCTA identity verification status current in canonical_persons
    if kind.contains("person-with-significant-control") {
        let Some(data) = env.data.as_ref() else {
            return Ok(false);
        };
        let Some(name) = data.get("name").and_then(Value::as_str).map(str::trim) else {
            return Ok(false);
        };
        let Some(idv) = data.get("identity_verification_details") else {
            return Ok(false);
        };

let verified_on = idv
            .get("appointment_verification_start_on")
            .or_else(|| idv.get("identity_verified_on"))
            .and_then(Value::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let ended_on = idv
            .get("appointment_verification_end_on")
            .and_then(Value::as_str);

        let idv_state: i16 = if ended_on.is_some() {
            2 // verification_ended
        } else if verified_on.is_some() {
            1 // verification_shown
        } else {
            0 // no_info_returned
        };

        let updated = sqlx::query(
            "UPDATE canonical_persons
             SET idv_state = $2,
                 idv_verified_on = COALESCE($3, idv_verified_on)
             WHERE LOWER(display_name) = LOWER($1)",
        )
        .bind(name)
        .bind(idv_state)
        .bind(verified_on)
        .execute(&ctx.db)
        .await?;

        if updated.rows_affected() > 0 {
            println!(
                "[{stream_name}] updated ECCTA IDV for '{name}' -> state={idv_state} (tp={})",
                env.event.timepoint
            );
            return Ok(true);
        }
    }

    Ok(false)
}

fn extract_company_number(env: &ChStreamEnvelope) -> Option<String> {
    if let Some(uri) = env.resource_uri.as_deref() {
        let parts: Vec<&str> = uri.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("company") {
            if let Some(norm) = normalize_uk_company_number(parts[1]) {
                return Some(norm);
            }
        }
    }
    env.resource_id
        .as_deref()
        .and_then(normalize_uk_company_number)
}

fn extract_disqualified_person(data: &Value) -> Option<(String, Option<i16>, Option<i16>)> {
    let display_name = if let Some(full) = data.get("name").and_then(Value::as_str) {
        full.trim().to_string()
    } else {
        let forename = data.get("forename").and_then(Value::as_str).unwrap_or("").trim();
        let surname = data.get("surname").and_then(Value::as_str).unwrap_or("").trim();
        let combined = format!("{forename} {surname}").trim().to_string();
        if combined.is_empty() {
            return None;
        }
        combined
    };

    let (dob_year, dob_month) = if let Some(dob_str) = data.get("date_of_birth").and_then(Value::as_str) {
        if let Ok(d) = NaiveDate::parse_from_str(dob_str, "%Y-%m-%d") {
            use chrono::Datelike;
            (Some(d.year() as i16), Some(d.month() as i16))
        } else {
            (None, None)
        }
    } else if let Some(dob_obj) = data.get("date_of_birth").and_then(Value::as_object) {
        let y = dob_obj.get("year").and_then(Value::as_i64).map(|v| v as i16);
        let m = dob_obj.get("month").and_then(Value::as_i64).map(|v| v as i16);
        (y, m)
    } else {
        (None, None)
    };

    Some((display_name, dob_year, dob_month))
}

async fn post_delta_flag(
    ctx: &WorkerCtx,
    node_id: u32,
    flag: &str,
    enabled: bool,
    reason: String,
) -> Result<()> {
    let url = format!("{}/api/v1/internal/delta/flag", ctx.api_base_url);
    let mut req = ctx.http.post(&url).json(&DeltaFlagPayload {
        node_id,
        flag,
        enabled,
        reason,
    });

    if let Some(ref token) = ctx.internal_api_token {
        req = req.header("x-mornoom-internal-token", token);
    }

    let resp = req
        .send()
        .await
        .with_context(|| format!("POST {url} failed"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("mornoom_api delta endpoint returned {status}: {body}");
    }

    let body = resp.text().await.unwrap_or_default();
    println!("[stream_ch -> mornoom_api] node={node_id} flag={flag} enabled={enabled} => {body}");
    Ok(())
}

async fn load_checkpoint(db: &PgPool, stream_name: &str) -> Result<Option<i64>> {
    let tp: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT last_timepoint FROM stream_checkpoints WHERE stream_name = $1",
    )
    .bind(stream_name)
    .fetch_optional(db)
    .await?;
    Ok(tp.flatten())
}

async fn save_checkpoint(
    db: &PgPool,
    stream_name: &str,
    timepoint: i64,
    status: &str,
    err: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO stream_checkpoints (stream_name, last_timepoint, events_processed, last_status, last_error, last_event_at, updated_at)
         VALUES ($1, $2, 1, $3, $4, now(), now())
         ON CONFLICT (stream_name) DO UPDATE
         SET last_timepoint   = GREATEST(COALESCE(stream_checkpoints.last_timepoint, 0), EXCLUDED.last_timepoint),
             events_processed = stream_checkpoints.events_processed + 1,
             last_status      = EXCLUDED.last_status,
             last_error       = EXCLUDED.last_error,
             last_event_at    = now(),
             updated_at       = now()",
    )
    .bind(stream_name)
    .bind(timepoint)
    .bind(status)
    .bind(err)
    .execute(db)
    .await?;
    Ok(())
}

async fn mark_stream_status(
    db: &PgPool,
    stream_name: &str,
    status: &str,
    err: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO stream_checkpoints (stream_name, last_status, last_error, updated_at)
         VALUES ($1, $2, $3, now())
         ON CONFLICT (stream_name) DO UPDATE
         SET last_status = EXCLUDED.last_status,
             last_error  = EXCLUDED.last_error,
             updated_at  = now()",
    )
    .bind(stream_name)
    .bind(status)
    .bind(err)
    .execute(db)
    .await?;
    Ok(())
}

async fn clear_stale_timepoint(db: &PgPool, stream_name: &str, msg: &str) -> Result<()> {
    sqlx::query(
        "UPDATE stream_checkpoints
         SET last_timepoint = NULL, last_status = 'reset_416', last_error = $2, updated_at = now()
         WHERE stream_name = $1",
    )
    .bind(stream_name)
    .bind(msg)
    .execute(db)
    .await?;
    Ok(())
}