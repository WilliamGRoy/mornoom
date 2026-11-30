use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event, Sse},
        IntoResponse,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use std::convert::Infallible;
use std::time::Duration;
use chrono::{DateTime, NaiveDate, Utc};
use clap::Parser;
use mornoom::csr::{MmapCsr, NodeMeta, PackedEdgeAttr};
use mornoom::normalize_uk_company_number;
use mornoom::overlay::DeltaOverlay;
use mornoom::phoenix::{detect_phoenix_chains, PhoenixChain};
use mornoom::ppr::{compute_6hop_ppr_scores, explain_top_contributors, MmapPprScores, RiskContributor};
use mornoom::view::{GraphView, LiveGraphView};
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(about = "mornoom local Axum API for company search and multi-hop risk dossiers")]
struct Args {
    /// PostgreSQL 18 connection string
    #[arg(
        long,
        env = "DATABASE_URL",
        default_value = "postgres://mornoom_dev:devpassword@127.0.0.1:5432/mornoom"
    )]
    database_url: String,

    /// Path to compiled MmapCsr binary
    #[arg(long, env = "CSR_PATH", default_value = "./dev-data/snapshots/dev/graph.csr")]
    csr_path: PathBuf,

    /// Optional path to precomputed MmapPprScores binary; if missing, computes on startup
    #[arg(long, env = "PPR_PATH", default_value = "./dev-data/snapshots/dev/ppr.bin")]
    ppr_path: PathBuf,

    /// Local bind address
    #[arg(long, env = "API_BIND_ADDR", default_value = "127.0.0.1:8080")]
    bind_addr: SocketAddr,
}

struct GraphSnapshot {
    csr: MmapCsr,
    ppr_scores: Vec<f32>,
    ppr_file: Option<MmapPprScores>,
    delta: RwLock<DeltaOverlay>,
}

impl GraphSnapshot {
    fn score_0_to_100(&self, node_id: u32) -> f32 {
        if let Some(ref ppr) = self.ppr_file {
            ppr.score_0_to_100(node_id)
        } else {
            self.ppr_scores.get(node_id as usize).copied().unwrap_or(0.0)
        }
    }
}

struct AppState {
    db: PgPool,
    snapshot: Arc<ArcSwap<GraphSnapshot>>,
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.status, self.message).into_response()
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect(&args.database_url)
        .await
        .context("connecting to mornoom PostgreSQL 18")?;

    let csr = MmapCsr::open(&args.csr_path)
        .with_context(|| format!("opening CSR snapshot at {}", args.csr_path.display()))?;

    let (ppr_file, ppr_scores) = if args.ppr_path.exists() {
        let pf = MmapPprScores::open(&args.ppr_path)
            .with_context(|| format!("opening PPR file at {}", args.ppr_path.display()))?;
        (Some(pf), Vec::new())
    } else {
        let overlay = DeltaOverlay::new(csr.header.watermark_seq, csr.node_count());
        let view = LiveGraphView::new(&csr, &overlay);
        let computed = compute_6hop_ppr_scores(&view);
        (None, computed)
    };

    let delta = RwLock::new(DeltaOverlay::new(csr.header.watermark_seq, csr.node_count()));
    let snapshot = Arc::new(ArcSwap::from_pointee(GraphSnapshot {
        csr,
        ppr_scores,
        ppr_file,
        delta,
    }));

    let state = Arc::new(AppState { db, snapshot });

let app = Router::new()
    .route("/api/v1/companies/search", get(search_companies))
    .route("/api/v1/companies/{number}/dossier", get(get_company_dossier))
    .route("/api/v1/watchlist", get(list_watchlist))
    .route(
        "/api/v1/watchlist/{number}/toggle",
        post(toggle_watchlist_company),
    )
    .route("/api/v1/alerts", get(list_alerts))
    .route("/api/v1/alerts/stream", get(stream_alerts_sse))
    .route("/api/v1/alerts/{id}/read", post(mark_alert_read))
    .with_state(state);

    let listener = tokio::net::TcpListener::bind(args.bind_addr)
        .await
        .with_context(|| format!("binding Axum server to {}", args.bind_addr))?;

    println!("mornoom_api listening on http://{}", args.bind_addr);
    axum::serve(listener, app).await.context("running Axum server")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 1. GET /api/v1/companies/search?q=...&limit=...
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
}

fn default_search_limit() -> i64 {
    10
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanySearchHitDto {
    node_id: u32,
    company_number: String,
    company_name: String,
    postcode: Option<String>,
    active: bool,
    insolvent: bool,
    sanctioned: bool,
    ppr_score_100: f32,
}

#[derive(sqlx::FromRow)]
struct SearchRow {
    node_id: i32,
    company_number: String,
    company_name: String,
    postcode: Option<String>,
}

async fn search_companies(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<CompanySearchHitDto>>, ApiError> {
    let term = query.q.trim();
    if term.len() < 2 {
        return Ok(Json(Vec::new()));
    }
    let limit = query.limit.clamp(1, 25);

    let cleaned_num: String = term
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let looks_like_number = cleaned_num.len() <= 8
        && cleaned_num.chars().filter(|c| c.is_ascii_digit()).count() >= 4;

    let rows: Vec<SearchRow> = if looks_like_number {
        let num_prefix = format!("{cleaned_num}%");
        let padded_exact = if cleaned_num.bytes().all(|b| b.is_ascii_digit()) {
            format!("{:0>8}", cleaned_num)
        } else {
            cleaned_num.clone()
        };

        sqlx::query_as(
            "SELECT c.node_id, c.company_number, c.company_name, c.postcode
             FROM companies c
             WHERE c.company_number = $1 OR c.company_number LIKE $2
             ORDER BY (c.company_number = $1) DESC, c.company_number ASC
             LIMIT $3",
        )
        .bind(&padded_exact)
        .bind(&num_prefix)
        .bind(limit)
        .fetch_all(&state.db)
        .await
        .map_err(ApiError::internal)?
    } else {
        let mut tx = state.db.begin().await.map_err(ApiError::internal)?;
        sqlx::query("SET LOCAL pg_trgm.word_similarity_threshold = 0.35")
            .execute(&mut *tx)
            .await
            .map_err(ApiError::internal)?;

        let prefix = format!("{}%", escape_like(term));
        let hits = sqlx::query_as::<_, SearchRow>(
            "SELECT c.node_id, c.company_number, c.company_name, c.postcode
             FROM companies c
             WHERE c.company_name ILIKE $1 OR $2 <% c.company_name
             ORDER BY (c.company_name ILIKE $1) DESC,
                      word_similarity($2, c.company_name) DESC,
                      c.company_name ASC
             LIMIT $3",
        )
        .bind(&prefix)
        .bind(term)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(ApiError::internal)?;

        tx.commit().await.map_err(ApiError::internal)?;
        hits
    };

    let snap = state.snapshot.load_full();
    let delta = snap.delta.read();
    let view = LiveGraphView::new(&snap.csr, &delta);

    let results = rows
        .into_iter()
        .filter_map(|r| {
            let uid = u32::try_from(r.node_id).ok()?;
            let meta = view.node_meta(uid);
            Some(CompanySearchHitDto {
                node_id: uid,
                company_number: r.company_number,
                company_name: r.company_name,
                postcode: r.postcode,
                active: meta.is_active(),
                insolvent: meta.is_insolvent(),
                sanctioned: meta.is_sanctioned(),
                ppr_score_100: snap.score_0_to_100(uid),
            })
        })
        .collect();

    Ok(Json(results))
}

// ---------------------------------------------------------------------------
// 2. GET /api/v1/companies/{number}/dossier?maxHops=...&includePhoenix=...
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DossierQuery {
    #[serde(default = "default_max_hops")]
    max_hops: u8,
    #[serde(default = "default_include_phoenix")]
    include_phoenix: bool,
}

fn default_max_hops() -> u8 {
    3
}

fn default_include_phoenix() -> bool {
    true
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RiskBand {
    Low,
    Elevated,
    High,
    Critical,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RiskSummaryDto {
    network_ppr_score_100: f32,
    risk_band: RiskBand,
    nearest_risk_hops: Option<u8>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanyDetailDto {
    company_number: String,
    postcode: Option<String>,
    incorporated_on: Option<NaiveDate>,
    dissolved_on: Option<NaiveDate>,
    sic_codes: Vec<i32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersonDetailDto {
    dob_year: Option<i16>,
    dob_month: Option<i16>,
    nationality: Option<String>,
    idv_state: &'static str,
    idv_verified_on: Option<NaiveDate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntityFlagsDto {
    active: bool,
    insolvent: bool,
    sanctioned: bool,
    disqualified: bool,
    supernode: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DossierEntityDto {
    node_id: u32,
    kind: &'static str,
    external_key: String,
    label: String,
    degree: u16,
    flags: EntityFlagsDto,
    company: Option<CompanyDetailDto>,
    person: Option<PersonDetailDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DossierEdgeDto {
    src: u32,
    dst: u32,
    kind: &'static str,
    active: bool,
    corporate: bool,
    confidence: u8,
    from_year: Option<u16>,
    to_year: Option<u16>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PhoenixChainDto {
    ancestor_company_id: u32,
    hops: u8,
    boosted_score: f32,
    path_node_ids: Vec<u32>,
    sic_division_match: bool,
    postcode_prefix_match: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PhoenixSummaryDto {
    distinct_distressed_ancestors: usize,
    chains: Vec<PhoenixChainDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProvenanceDto {
    traversal_ms: f64,
    snapshot_watermark_seq: i64,
    generated_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanyRiskDossierDto {
    target_node_id: u32,
    risk_summary: RiskSummaryDto,
    nearest_risk_path: Option<Vec<u32>>,
    ppr_contributors: Vec<RiskContributor>,
    phoenix: Option<PhoenixSummaryDto>,
    entities: HashMap<String, DossierEntityDto>,
    edges: Vec<DossierEdgeDto>,
    provenance: ProvenanceDto,
}

struct TraversalResult {
    target_node_id: u32,
    ppr_score_100: f32,
    nearest_risk_path: Option<Vec<u32>>,
    nearest_risk_hops: Option<u8>,
    ppr_contributors: Vec<RiskContributor>,
    phoenix_chains: Vec<PhoenixChain>,
    distinct_distressed_ancestors: usize,
    subgraph_node_ids: Vec<u32>,
    subgraph_edges: Vec<(u32, u32, PackedEdgeAttr)>,
    watermark_seq: i64,
    traversal_ms: f64,
}

#[derive(sqlx::FromRow)]
struct BaseNodeRow {
    node_id: i32,
    node_kind: i16,
    external_key: String,
}

#[derive(sqlx::FromRow)]
struct CompanyInfoRow {
    node_id: i32,
    company_number: String,
    company_name: String,
    incorporated_on: Option<NaiveDate>,
    dissolved_on: Option<NaiveDate>,
    sic_codes: Vec<i32>,
    postcode: Option<String>,
}

#[derive(sqlx::FromRow)]
struct PersonInfoRow {
    node_id: i32,
    display_name: String,
    dob_year: Option<i16>,
    dob_month: Option<i16>,
    nationality: Option<String>,
    idv_state: i16,
    idv_verified_on: Option<NaiveDate>,
}

async fn get_company_dossier(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
    Query(query): Query<DossierQuery>,
) -> Result<Json<CompanyRiskDossierDto>, ApiError> {
    let company_number = normalize_uk_company_number(&raw_number)
        .ok_or_else(|| ApiError::bad_request("invalid UK company number"))?;

    let target_node_id_i32: i32 = sqlx::query_scalar(
        "SELECT node_id FROM companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .fetch_optional(&state.db)
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::not_found(format!("company {company_number} not found")))?;

    let target_node_id = u32::try_from(target_node_id_i32)
        .map_err(|_| ApiError::internal("invalid node_id"))?;

    let max_hops = query.max_hops.clamp(1, 6);
    let include_phoenix = query.include_phoenix;
    let snap = state.snapshot.load_full();

    let trav = tokio::task::spawn_blocking(move || -> Result<TraversalResult, ApiError> {
        let t0 = Instant::now();
        let delta = snap.delta.read();
        let view = LiveGraphView::new(&snap.csr, &delta);

        if target_node_id >= view.node_count() {
            return Err(ApiError::not_found(
                "company node_id exceeds active CSR snapshot; run daily rebuild or delta sync",
            ));
        }

        let ppr_score_100 = snap.score_0_to_100(target_node_id);
        let ppr_contributors = explain_top_contributors(&view, target_node_id, 6, 6);

        let phoenix_report = if include_phoenix {
            Some(detect_phoenix_chains(&view, target_node_id, 6, 8))
        } else {
            None
        };

        // Undirected hop expansion up to `max_hops` (skipping supernodes past hop 2)
        let mut hop_of: FxHashMap<u32, u8> = FxHashMap::default();
        let mut parent: FxHashMap<u32, u32> = FxHashMap::default();
        let mut queue = VecDeque::new();
        hop_of.insert(target_node_id, 0);
        queue.push_back((target_node_id, 0u8));

        let mut nearest_risk_path: Option<Vec<u32>> = None;
        let mut nearest_risk_hops: Option<u8> = None;

        while let Some((curr, d)) = queue.pop_front() {
            if d >= max_hops {
                continue;
            }
            let next_d = d + 1;
            let mut visit_nbr = |nbr: u32| {
                let n_meta = view.node_meta(nbr);
                if n_meta.is_supernode() && next_d > 2 {
                    return;
                }
                if !hop_of.contains_key(&nbr) {
                    hop_of.insert(nbr, next_d);
                    parent.insert(nbr, curr);
                    queue.push_back((nbr, next_d));

                    if nbr != target_node_id
                        && (n_meta.is_sanctioned() || n_meta.is_disqualified())
                        && nearest_risk_hops.is_none()
                    {
                        nearest_risk_hops = Some(next_d);
                        let mut p = Vec::new();
                        let mut c = Some(nbr);
                        while let Some(node) = c {
                            p.push(node);
                            c = parent.get(&node).copied();
                        }
                        p.reverse();
                        nearest_risk_path = Some(p);
                    }
                }
            };

            view.for_each_out(curr, |dst, _| visit_nbr(dst));
            view.for_each_in(curr, |src, _| visit_nbr(src));
        }

        // Collect all nodes participating in the local subgraph, contributors, or phoenix chains
        let mut node_set: FxHashSet<u32> = hop_of.keys().copied().collect();
        for c in &ppr_contributors {
            for &id in &c.path_node_ids {
                node_set.insert(id);
            }
        }
        if let Some(ref pr) = phoenix_report {
            for ch in &pr.chains {
                for &id in &ch.path_node_ids {
                    node_set.insert(id);
                }
            }
        }

        // Collect deduplicated edges within the subgraph node set
        let mut seen_edges: FxHashSet<(u32, u32, u32)> = FxHashSet::default();
        let mut subgraph_edges: Vec<(u32, u32, PackedEdgeAttr)> = Vec::new();
        for &u in &node_set {
            view.for_each_out(u, |v, attr| {
                if node_set.contains(&v) && seen_edges.insert((u, v, attr.0)) {
                    subgraph_edges.push((u, v, attr));
                }
            });
        }

        let subgraph_node_ids: Vec<u32> = node_set.into_iter().collect();

        Ok(TraversalResult {
            target_node_id,
            ppr_score_100,
            nearest_risk_path,
            nearest_risk_hops,
            ppr_contributors,
            phoenix_chains: phoenix_report.as_ref().map(|r| r.chains.clone()).unwrap_or_default(),
            distinct_distressed_ancestors: phoenix_report
                .map(|r| r.distinct_distressed_ancestors)
                .unwrap_or(0),
            subgraph_node_ids,
            subgraph_edges,
            watermark_seq: snap.csr.header.watermark_seq,
            traversal_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    })
    .await
    .map_err(ApiError::internal)??;

    // Batched PostgreSQL hydration in two concurrent queries
    let id_slice: Vec<i32> = trav
        .subgraph_node_ids
        .iter()
        .filter_map(|&id| i32::try_from(id).ok())
        .collect();

    let (base_nodes, company_rows, person_rows) = tokio::try_join!(
        sqlx::query_as::<_, BaseNodeRow>(
            "SELECT node_id, node_kind, external_key FROM graph_nodes WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
        sqlx::query_as::<_, CompanyInfoRow>(
            "SELECT node_id, company_number, company_name, incorporated_on, dissolved_on, sic_codes, postcode
             FROM companies WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
        sqlx::query_as::<_, PersonInfoRow>(
            "SELECT node_id, display_name, dob_year, dob_month, nationality, idv_state, idv_verified_on
             FROM canonical_persons WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
    )
    .map_err(ApiError::internal)?;

    let mut base_map: FxHashMap<u32, BaseNodeRow> = FxHashMap::default();
    for b in base_nodes {
        if let Ok(uid) = u32::try_from(b.node_id) {
            base_map.insert(uid, b);
        }
    }

    let mut co_map: FxHashMap<u32, CompanyInfoRow> = FxHashMap::default();
    for c in company_rows {
        if let Ok(uid) = u32::try_from(c.node_id) {
            co_map.insert(uid, c);
        }
    }

    let mut person_map: FxHashMap<u32, PersonInfoRow> = FxHashMap::default();
    for p in person_rows {
        if let Ok(uid) = u32::try_from(p.node_id) {
            person_map.insert(uid, p);
        }
    }

    let snap = state.snapshot.load_full();
    let delta = snap.delta.read();
    let view = LiveGraphView::new(&snap.csr, &delta);

    let mut entities: HashMap<String, DossierEntityDto> = HashMap::with_capacity(trav.subgraph_node_ids.len());
    for &uid in &trav.subgraph_node_ids {
        let meta = view.node_meta(uid);
        let base = base_map.get(&uid);
        let co = co_map.get(&uid);
        let person = person_map.get(&uid);

        let kind_str = match co.is_some().then_some(1).or_else(|| person.is_some().then_some(2)).unwrap_or_else(|| {
            base.map(|b| b.node_kind).unwrap_or(meta.kind() as i16)
        }) {
            1 => "company",
            2 => "person",
            3 => "address",
            _ => "other",
        };

        let external_key = base
            .map(|b| b.external_key.clone())
            .or_else(|| co.map(|c| format!("CH:{}", c.company_number)))
            .unwrap_or_else(|| format!("NODE:{uid}"));

        let label = co
            .map(|c| c.company_name.clone())
            .or_else(|| person.map(|p| p.display_name.clone()))
            .unwrap_or_else(|| external_key.clone());

        let company_dto = co.map(|c| CompanyDetailDto {
            company_number: c.company_number.clone(),
            postcode: c.postcode.clone(),
            incorporated_on: c.incorporated_on,
            dissolved_on: c.dissolved_on,
            sic_codes: c.sic_codes.clone(),
        });

        let person_dto = person.map(|p| PersonDetailDto {
            dob_year: p.dob_year,
            dob_month: p.dob_month,
            nationality: p.nationality.clone(),
            idv_state: match p.idv_state {
                1 => "verification_shown",
                2 => "verification_ended",
                _ => "no_info_returned",
            },
            idv_verified_on: p.idv_verified_on,
        });

        entities.insert(
            uid.to_string(),
            DossierEntityDto {
                node_id: uid,
                kind: kind_str,
                external_key,
                label,
                degree: meta.degree(),
                flags: EntityFlagsDto {
                    active: meta.is_active(),
                    insolvent: meta.is_insolvent(),
                    sanctioned: meta.is_sanctioned(),
                    disqualified: meta.is_disqualified(),
                    supernode: meta.is_supernode(),
                },
                company: company_dto,
                person: person_dto,
            },
        );
    }

    let edges: Vec<DossierEdgeDto> = trav
        .subgraph_edges
        .into_iter()
        .map(|(src, dst, attr)| DossierEdgeDto {
            src,
            dst,
            kind: match attr.kind() {
                PackedEdgeAttr::KIND_OFFICER_OF => "officer_of",
                PackedEdgeAttr::KIND_PSC_OF => "psc_of",
                PackedEdgeAttr::KIND_REGISTERED_AT => "registered_at",
                PackedEdgeAttr::KIND_POSSIBLE_MATCH => "possible_match",
                _ => "link",
            },
            active: attr.is_active(),
            corporate: attr.is_corporate(),
            confidence: attr.confidence(),
            from_year: attr.from_year_opt(),
            to_year: attr.to_year_opt(),
        })
        .collect();

    let target_co = co_map.get(&trav.target_node_id);
    let target_sic_divs: FxHashSet<i32> = target_co
        .map(|c| c.sic_codes.iter().map(|s| s / 1000).collect())
        .unwrap_or_default();
    let target_pc_prefix: Option<String> = target_co
        .and_then(|c| c.postcode.as_deref())
        .and_then(|pc| pc.split_whitespace().next())
        .map(|s| s.to_ascii_uppercase());

    let phoenix_dto = include_phoenix.then(|| {
        let chains = trav
            .phoenix_chains
            .into_iter()
            .map(|ch| {
                let anc = co_map.get(&ch.ancestor_company_id);
                let sic_division_match = anc
                    .map(|a| {
                        a.sic_codes
                            .iter()
                            .any(|s| target_sic_divs.contains(&(s / 1000)))
                    })
                    .unwrap_or(false);
                let anc_prefix = anc
                    .and_then(|a| a.postcode.as_deref())
                    .and_then(|pc| pc.split_whitespace().next())
                    .map(|s| s.to_ascii_uppercase());
                let postcode_prefix_match = match (&target_pc_prefix, anc_prefix) {
                    (Some(t), Some(a)) => t == &a,
                    _ => false,
                };

                PhoenixChainDto {
                    ancestor_company_id: ch.ancestor_company_id,
                    hops: ch.hops,
                    boosted_score: ch.boosted_score,
                    path_node_ids: ch.path_node_ids,
                    sic_division_match,
                    postcode_prefix_match,
                }
            })
            .collect();

        PhoenixSummaryDto {
            distinct_distressed_ancestors: trav.distinct_distressed_ancestors,
            chains,
        }
    });

    let target_meta = view.node_meta(trav.target_node_id);
    let risk_band = compute_risk_band(
        target_meta,
        trav.ppr_score_100,
        trav.nearest_risk_hops,
        trav.distinct_distressed_ancestors,
    );

    Ok(Json(CompanyRiskDossierDto {
        target_node_id: trav.target_node_id,
        risk_summary: RiskSummaryDto {
            network_ppr_score_100: trav.ppr_score_100,
            risk_band,
            nearest_risk_hops: trav.nearest_risk_hops,
        },
        nearest_risk_path: trav.nearest_risk_path,
        ppr_contributors: trav.ppr_contributors,
        phoenix: phoenix_dto,
        entities,
        edges,
        provenance: ProvenanceDto {
            traversal_ms: trav.traversal_ms,
            snapshot_watermark_seq: trav.watermark_seq,
            generated_at: Utc::now(),
        },
    }))
}

fn compute_risk_band(
    meta: NodeMeta,
    ppr_100: f32,
    nearest_hops: Option<u8>,
    phoenix_ancestors: usize,
) -> RiskBand {
    if meta.is_sanctioned() || ppr_100 >= 75.0 || nearest_hops == Some(1) {
        RiskBand::Critical
    } else if meta.is_disqualified() || meta.is_insolvent() || ppr_100 >= 45.0 || phoenix_ancestors >= 2
    {
        RiskBand::High
    } else if ppr_100 >= 15.0 || phoenix_ancestors >= 1 || nearest_hops == Some(2) {
        RiskBand::Elevated
    } else {
        RiskBand::Low
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WatchlistItemDto {
    company_number: String,
    company_name: String,
    node_id: u32,
    ppr_score_100: f32,
    note: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToggleWatchlistResponseDto {
    company_number: String,
    watched: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleWatchlistBody {
    note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct RiskAlertDto {
    #[sqlx(rename = "alert_id")]
    alert_id: i64,
    #[sqlx(rename = "company_number")]
    company_number: String,
    #[sqlx(rename = "company_name")]
    company_name: String,
    severity: String,
    title: String,
    detail: String,
    #[sqlx(rename = "ppr_score_100")]
    ppr_score_100: f32,
    #[sqlx(rename = "is_read")]
    is_read: bool,
    #[sqlx(rename = "created_at")]
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlertsQuery {
    #[serde(default = "default_alerts_limit")]
    limit: i64,
}

fn default_alerts_limit() -> i64 {
    25
}

async fn list_watchlist(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<WatchlistItemDto>>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        company_number: String,
        company_name: String,
        node_id: i32,
        note: Option<String>,
        created_at: DateTime<Utc>,
    }

    let rows = sqlx::query_as::<_, Row>(
        "SELECT w.company_number, c.company_name, w.node_id, w.note, w.created_at
         FROM watched_companies w
         JOIN companies c ON c.company_number = w.company_number
         ORDER BY w.created_at DESC",
    )
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    let snap = state.snapshot.load_full();
    let items = rows
        .into_iter()
        .filter_map(|r| {
            let uid = u32::try_from(r.node_id).ok()?;
            Some(WatchlistItemDto {
                company_number: r.company_number,
                company_name: r.company_name,
                node_id: uid,
                ppr_score_100: snap.score_0_to_100(uid),
                note: r.note,
                created_at: r.created_at,
            })
        })
        .collect();

    Ok(Json(items))
}

async fn toggle_watchlist_company(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
    body: Option<Json<ToggleWatchlistBody>>,
) -> Result<Json<ToggleWatchlistResponseDto>, ApiError> {
    let company_number = normalize_uk_company_number(&raw_number)
        .ok_or_else(|| ApiError::bad_request("invalid UK company number"))?;

    let node_id: i32 = sqlx::query_scalar(
        "SELECT node_id FROM companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .fetch_optional(&state.db)
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::not_found(format!("company {company_number} not found")))?;

    let deleted = sqlx::query(
        "DELETE FROM watched_companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .execute(&state.db)
    .await
    .map_err(ApiError::internal)?;

    if deleted.rows_affected() > 0 {
        return Ok(Json(ToggleWatchlistResponseDto {
            company_number,
            watched: false,
        }));
    }

    let note = body.and_then(|b| b.note.clone());
    sqlx::query(
        "INSERT INTO watched_companies (company_number, node_id, note)
         VALUES ($1, $2, $3)
         ON CONFLICT (company_number) DO UPDATE SET note = EXCLUDED.note",
    )
    .bind(&company_number)
    .bind(node_id)
    .bind(note)
    .execute(&state.db)
    .await
    .map_err(ApiError::internal)?;

    Ok(Json(ToggleWatchlistResponseDto {
        company_number,
        watched: true,
    }))
}

async fn list_alerts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AlertsQuery>,
) -> Result<Json<Vec<RiskAlertDto>>, ApiError> {
    let limit = query.limit.clamp(1, 100);
    let rows = sqlx::query_as::<_, RiskAlertDto>(
        "SELECT alert_id, company_number, company_name, severity, title, detail, ppr_score_100, is_read, created_at
         FROM risk_alerts
         ORDER BY alert_id DESC
         LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    Ok(Json(rows))
}

async fn mark_alert_read(
    State(state): State<Arc<AppState>>,
    Path(alert_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    sqlx::query("UPDATE risk_alerts SET is_read = TRUE WHERE alert_id = $1")
        .bind(alert_id)
        .execute(&state.db)
        .await
        .map_err(ApiError::internal)?;

    Ok(StatusCode::NO_CONTENT)
}

async fn stream_alerts_sse(
    State(state): State<Arc<AppState>>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let mut listener = PgListener::connect_with(&state.db)
        .await
        .map_err(ApiError::internal)?;
    listener
        .listen("mornoom_alerts")
        .await
        .map_err(ApiError::internal)?;

    let stream = async_stream::stream! {
        loop {
            match tokio::time::timeout(Duration::from_secs(20), listener.recv()).await {
                Ok(Ok(notif)) => {
                    yield Ok(Event::default().event("risk_alert").data(notif.payload()));
                }
                Ok(Err(_)) => {
                    yield Ok(Event::default().event("error").data("{\"message\":\"pg_listener_error\"}"));
                    break;
                }
                Err(_) => {
                    // Periodic keep-alive comment prevents idle proxy/browser timeouts
                    yield Ok(Event::default().comment("keepalive"));
                }
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

