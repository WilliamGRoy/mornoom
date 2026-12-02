import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  Background,
  Controls,
  MarkerType,
  MiniMap,
  ReactFlow,
  type Edge,
} from "@xyflow/react";
import {
  AlertTriangle,
  Check,
  Copy,
  Download,
  FileCheck2,
  Flame,
  GitBranch,
  Layers,
  Loader2,
  X,
} from "lucide-react";
import { EntityNode, type EntityFlowNode } from "./EntityNode";
import type {
  CompanyRiskDossierDto,
  DossierEdgeDto,
  DossierEntityDto,
  RiskBand,
} from "../types/dossier";

interface RiskDossierViewerProps {
  companyNumber: string;
  maxHops?: number;
  includePhoenix?: boolean;
}

interface ExportAuditRecordDto {
  exportId: string;
  companyNumber: string;
  companyName: string;
  maxHops: number;
  includePhoenix: boolean;
  pprScore100: number;
  snapshotWatermark: number;
  deltaSeq: number;
  pdfStandard: string;
  payloadSha256: string;
  pdfSha256: string;
  pdfSizeBytes: number;
  requestedBy: string;
  createdAt: string;
}

type HighlightSelection =
  | { kind: "none" }
  | { kind: "nearest" }
  | { kind: "ppr"; index: number }
  | { kind: "phoenix"; index: number };

const NODE_TYPES = { entity: EntityNode };
const DEFAULT_EDGE_OPTIONS = {
  animated: false,
};

const RISK_BADGE_STYLES: Record<RiskBand, string> = {
  low: "bg-emerald-100 text-emerald-800 border-emerald-200",
  elevated: "bg-amber-100 text-amber-900 border-amber-200",
  high: "bg-orange-100 text-orange-900 border-orange-200",
  critical: "bg-rose-100 text-rose-900 border-rose-200",
};

function formatIdvStatus(idvState: string): {
  label: string;
  className: string;
} {
  switch (idvState) {
    case "verification_shown":
      return {
        label: "Verified",
        className: "border-emerald-200 bg-emerald-50 text-emerald-700",
      };
    case "verification_ended":
      return {
        label: "Verification Ended",
        className: "border-amber-200 bg-amber-50 text-amber-800",
      };
    default:
      return {
        label: "No Info Returned",
        className: "border-slate-200 bg-slate-100 text-slate-600",
      };
  }
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function computeHopMap(dossier: CompanyRiskDossierDto): Map<number, number> {
  const hops = new Map<number, number>();
  const adj = new Map<number, number[]>();

  const addUndirected = (a: number, b: number) => {
    const listA = adj.get(a) ?? [];
    listA.push(b);
    adj.set(a, listA);

    const listB = adj.get(b) ?? [];
    listB.push(a);
    adj.set(b, listB);
  };

  for (const e of dossier.edges) {
    addUndirected(e.src, e.dst);
  }

  const root = dossier.targetNodeId;
  hops.set(root, 0);
  const queue: number[] = [root];

  while (queue.length > 0) {
    const curr = queue.shift()!;
    const d = hops.get(curr)!;
    for (const nxt of adj.get(curr) ?? []) {
      if (!hops.has(nxt)) {
        hops.set(nxt, d + 1);
        queue.push(nxt);
      }
    }
  }

  for (const key of Object.keys(dossier.entities)) {
    const id = Number(key);
    if (!hops.has(id)) {
      hops.set(id, 1);
    }
  }

  return hops;
}

function formatYearRange(
  fromYear: number | null,
  toYear: number | null,
): string {
  if (fromYear && toYear) return `${fromYear}–${toYear}`;
  if (fromYear) return `From ${fromYear}`;
  if (toYear) return `To ${toYear}`;
  return "Dates unknown";
}

export const RiskDossierViewer: React.FC<RiskDossierViewerProps> = ({
  companyNumber,
  maxHops: initialMaxHops = 3,
  includePhoenix = true,
}) => {
  const [maxHops, setMaxHops] = useState<number>(initialMaxHops);
  const [maxNodes, setMaxNodes] = useState<number>(500);
  const [skipSupernodes, setSkipSupernodes] = useState<boolean>(true);

  const [dossier, setDossier] = useState<CompanyRiskDossierDto | null>(null);
  const [loading, setLoading] = useState<boolean>(false);
  const [error, setError] = useState<string | null>(null);
  const [highlight, setHighlight] = useState<HighlightSelection>({
    kind: "none",
  });
  const [selectedEntity, setSelectedEntity] = useState<DossierEntityDto | null>(
    null,
  );
  const [selectedEdge, setSelectedEdge] = useState<DossierEdgeDto | null>(null);

  const [exporting, setExporting] = useState<boolean>(false);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exports, setExports] = useState<ExportAuditRecordDto[]>([]);
  const [copiedSha, setCopiedSha] = useState<string | null>(null);

  useEffect(() => {
    setMaxHops(initialMaxHops);
  }, [initialMaxHops]);

  const loadExports = useCallback(
    async (coNum: string, signal?: AbortSignal) => {
      try {
        const res = await fetch(
          `/api/v1/companies/${encodeURIComponent(coNum)}/exports`,
          { signal },
        );
        if (!res.ok) return;
        const rows = (await res.json()) as ExportAuditRecordDto[];
        setExports(rows);
      } catch (err: unknown) {
        if ((err as Error).name !== "AbortError") {
          setExports([]);
        }
      }
    },
    [],
  );

  useEffect(() => {
    const trimmed = companyNumber.trim();
    if (!trimmed) return;

    const controller = new AbortController();
    setLoading(true);
    setError(null);

    const params = new URLSearchParams({
      maxHops: String(maxHops),
      maxNodes: String(maxNodes),
      skipSupernodes: String(skipSupernodes),
      includePhoenix: String(includePhoenix),
    });

    fetch(
      `/api/v1/companies/${encodeURIComponent(trimmed)}/dossier?${params.toString()}`,
      { signal: controller.signal },
    )
      .then(async (res) => {
        if (!res.ok) {
          const text = await res.text();
          throw new Error(text || `HTTP ${res.status}`);
        }
        return (await res.json()) as CompanyRiskDossierDto;
      })
      .then((data) => {
        setDossier(data);
        setHighlight({ kind: "none" });
        setSelectedEntity(null);
        setSelectedEdge(null);
        const coNum =
          data.entities[String(data.targetNodeId)]?.company?.companyNumber ??
          trimmed;
        void loadExports(coNum, controller.signal);
      })
      .catch((err: unknown) => {
        if ((err as Error).name !== "AbortError") {
          setError((err as Error).message || String(err));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) {
          setLoading(false);
        }
      });

    return () => controller.abort();
  }, [
    companyNumber,
    maxHops,
    maxNodes,
    skipSupernodes,
    includePhoenix,
    loadExports,
  ]);

  const handleExportPdf = async () => {
    if (!dossier) return;
    const targetCoNum =
      dossier.entities[String(dossier.targetNodeId)]?.company?.companyNumber ??
      companyNumber.trim();

    setExporting(true);
    setExportError(null);

    try {
      const params = new URLSearchParams({
        maxHops: String(maxHops),
        includePhoenix: String(includePhoenix),
        pdfStandard: "a-2u",
      });

      const res = await fetch(
        `/api/v1/companies/${encodeURIComponent(targetCoNum)}/dossier/export.pdf?${params.toString()}`,
      );
      if (!res.ok) {
        const text = await res.text();
        throw new Error(text || `Export failed (HTTP ${res.status})`);
      }

      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = `mornoom-dossier-${targetCoNum}.pdf`;
      document.body.appendChild(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);

      await loadExports(targetCoNum);
    } catch (err: unknown) {
      setExportError((err as Error).message || "Failed to export PDF/A-2u");
    } finally {
      setExporting(false);
    }
  };

  const handleCopySha = async (sha: string) => {
    try {
      await navigator.clipboard.writeText(sha);
      setCopiedSha(sha);
      window.setTimeout(() => {
        setCopiedSha((prev) => (prev === sha ? null : prev));
      }, 2000);
    } catch {
      // Clipboard API unavailable in restricted context
    }
  };

  const handleNodeClick = useCallback(
    (_evt: React.MouseEvent, node: { id: string }) => {
      if (!dossier) return;
      setSelectedEdge(null);
      setSelectedEntity(dossier.entities[node.id] ?? null);
    },
    [dossier],
  );

  const handleEdgeClick = useCallback((_evt: React.MouseEvent, edge: Edge) => {
    const raw = (edge.data as { rawEdge?: DossierEdgeDto } | undefined)
      ?.rawEdge;
    if (raw) {
      setSelectedEntity(null);
      setSelectedEdge(raw);
    }
  }, []);

  const highlightedPathSet = useMemo<Set<number> | null>(() => {
    if (!dossier || highlight.kind === "none") return null;
    if (highlight.kind === "nearest" && dossier.nearestRiskPath) {
      return new Set(dossier.nearestRiskPath);
    }
    if (highlight.kind === "ppr") {
      const c = dossier.pprContributors[highlight.index];
      if (c) return new Set(c.pathNodeIds);
    }
    if (highlight.kind === "phoenix" && dossier.phoenix) {
      const ch = dossier.phoenix.chains[highlight.index];
      if (ch) return new Set(ch.pathNodeIds);
    }
    return null;
  }, [dossier, highlight]);

  const highlightedEdgePairs = useMemo<Set<string>>(() => {
    const pairs = new Set<string>();
    if (!dossier || highlight.kind === "none") return pairs;

    let path: number[] | undefined;
    if (highlight.kind === "nearest")
      path = dossier.nearestRiskPath ?? undefined;
    if (highlight.kind === "ppr")
      path = dossier.pprContributors[highlight.index]?.pathNodeIds;
    if (highlight.kind === "phoenix")
      path = dossier.phoenix?.chains[highlight.index]?.pathNodeIds;

    if (!path) return pairs;
    for (let i = 0; i + 1 < path.length; i++) {
      pairs.add(`${path[i]}->${path[i + 1]}`);
      pairs.add(`${path[i + 1]}->${path[i]}`);
    }
    return pairs;
  }, [dossier, highlight]);

  const { nodes, edges } = useMemo<{
    nodes: EntityFlowNode[];
    edges: Edge[];
  }>(() => {
    if (!dossier) return { nodes: [], edges: [] };

    const hopMap = computeHopMap(dossier);
    const columns = new Map<number, DossierEntityDto[]>();

    for (const entity of Object.values(dossier.entities)) {
      const h =
        entity.nodeId === dossier.targetNodeId
          ? 0
          : (hopMap.get(entity.nodeId) ?? 1);
      const bucket = columns.get(h) ?? [];
      bucket.push(entity);
      columns.set(h, bucket);
    }

    const sortedHops = Array.from(columns.keys()).sort((a, b) => a - b);
    const flowNodes: EntityFlowNode[] = [];

    for (const hop of sortedHops) {
      const bucket = columns.get(hop)!;
      bucket.sort((a, b) => a.label.localeCompare(b.label));
      const x = hop * 340;

      bucket.forEach((entity, idx) => {
        const y = (idx - (bucket.length - 1) / 2) * 145;
        const isTarget = entity.nodeId === dossier.targetNodeId;
        const isHighlighted = highlightedPathSet
          ? highlightedPathSet.has(entity.nodeId)
          : false;
        const isDimmed = highlightedPathSet ? !isHighlighted : false;

        flowNodes.push({
          id: String(entity.nodeId),
          type: "entity",
          position: { x, y },
          data: {
            entity,
            hop,
            isTarget,
            targetRiskBand: isTarget ? dossier.riskSummary.riskBand : undefined,
            isHighlighted,
            isDimmed,
          },
        });
      });
    }

    const flowEdges: Edge[] = dossier.edges.map((e, idx) => {
      const onPath =
        highlightedEdgePairs.has(`${e.src}->${e.dst}`) ||
        highlightedEdgePairs.has(`${e.dst}->${e.src}`);
      const isDimmed = highlightedPathSet ? !onPath : false;

      return {
        id: `e-${e.src}-${e.dst}-${e.kind}-${idx}`,
        source: String(e.src),
        target: String(e.dst),
        label: e.kind.replaceAll("_", " "),
        animated: onPath,
        style: {
          stroke: onPath ? "#d97706" : e.active ? "#64748b" : "#cbd5e1",
          strokeWidth: onPath ? 2.5 : 1.5,
          strokeDasharray: e.active ? undefined : "4 4",
          opacity: isDimmed ? 0.2 : 1,
        },
        labelStyle: {
          fontSize: 10,
          fontWeight: onPath ? 600 : 400,
          fill: onPath ? "#92400e" : "#475569",
        },
        markerEnd: {
          type: MarkerType.ArrowClosed,
          width: 14,
          height: 14,
          color: onPath ? "#d97706" : "#64748b",
        },
        data: { rawEdge: e },
      };
    });

    return { nodes: flowNodes, edges: flowEdges };
  }, [dossier, highlightedPathSet, highlightedEdgePairs]);

  if (loading && !dossier) {
    return (
      <div className="flex h-[560px] items-center justify-center rounded-xl border border-slate-200 bg-slate-50 text-sm text-slate-600">
        Loading risk dossier for {companyNumber}…
      </div>
    );
  }

  if (error) {
    return (
      <div className="rounded-xl border border-rose-200 bg-rose-50 p-4 text-sm text-rose-800">
        <div className="font-semibold">Unable to load dossier</div>
        <div className="mt-1 font-mono text-xs">{error}</div>
      </div>
    );
  }

  if (!dossier) {
    return null;
  }

  const targetEntity = dossier.entities[String(dossier.targetNodeId)];
  const band = dossier.riskSummary.riskBand;

  return (
    <div className="flex flex-col gap-4">
      {/* Top Risk Summary Bar */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-200 bg-white p-4 shadow-sm">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <h2 className="truncate text-lg font-bold text-slate-900">
              {targetEntity?.label ?? `Node ${dossier.targetNodeId}`}
            </h2>
            <span
              className={`rounded-full border px-2.5 py-0.5 text-xs font-semibold uppercase ${RISK_BADGE_STYLES[band]}`}
            >
              {band}
            </span>
            {loading && (
              <Loader2 className="h-4 w-4 animate-spin text-slate-400" />
            )}
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-3 font-mono text-xs text-slate-500">
            <span>
              PPR Score: {dossier.riskSummary.networkPprScore100.toFixed(1)}/100
            </span>
            <span>
              Nearest Risk:{" "}
              {dossier.riskSummary.nearestRiskHops != null
                ? `${dossier.riskSummary.nearestRiskHops} hop(s)`
                : "none in subgraph"}
            </span>
            <span>
              Graph: {nodes.length} nodes · {edges.length} edges
            </span>
            <span>
              Traversal: {dossier.provenance.traversalMs.toFixed(2)} ms
            </span>
            <span>Watermark: #{dossier.provenance.snapshotWatermarkSeq}</span>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => void handleExportPdf()}
            disabled={exporting}
            className="inline-flex items-center gap-1.5 rounded-lg border border-slate-900 bg-slate-900 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-slate-800 disabled:cursor-not-allowed disabled:opacity-60"
          >
            {exporting ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Download className="h-3.5 w-3.5" />
            )}
            {exporting ? "Exporting PDF/A-2u…" : "Export PDF/A-2u"}
          </button>

          {dossier.nearestRiskPath && (
            <button
              type="button"
              onClick={() =>
                setHighlight((prev) =>
                  prev.kind === "nearest"
                    ? { kind: "none" }
                    : { kind: "nearest" },
                )
              }
              className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition ${
                highlight.kind === "nearest"
                  ? "border-amber-600 bg-amber-600 text-white"
                  : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
              }`}
            >
              <AlertTriangle className="h-3.5 w-3.5" />
              Nearest Risk Path
            </button>
          )}

          {highlight.kind !== "none" && (
            <button
              type="button"
              onClick={() => setHighlight({ kind: "none" })}
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs text-slate-600 hover:bg-slate-50"
            >
              Clear Highlight
            </button>
          )}
        </div>
      </div>

      {/* Traversal Controls Bar (1–10 Hops, Max Nodes Cap, Supernode Filter) */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-200 bg-white px-4 py-2.5 shadow-sm">
        <div className="flex flex-wrap items-center gap-4 text-xs text-slate-700">
          <label className="flex items-center gap-2 font-medium">
            <span className="w-16 font-mono">Hops: {maxHops}</span>
            <input
              type="range"
              min={1}
              max={10}
              value={maxHops}
              onChange={(e) => setMaxHops(Number(e.target.value))}
              className="w-28 accent-slate-900"
            />
          </label>

          <label className="flex items-center gap-1.5 font-medium">
            <span>Cap</span>
            <select
              value={maxNodes}
              onChange={(e) => setMaxNodes(Number(e.target.value))}
              className="rounded-md border border-slate-300 bg-white px-2 py-1 text-xs text-slate-800"
            >
              <option value={200}>200 nodes</option>
              <option value={500}>500 nodes</option>
              <option value={1000}>1,000 nodes</option>
            </select>
          </label>

          <label className="flex cursor-pointer items-center gap-1.5 font-medium">
            <input
              type="checkbox"
              checked={skipSupernodes}
              onChange={(e) => setSkipSupernodes(e.target.checked)}
              className="rounded border-slate-300 accent-slate-900"
            />
            <span>Skip supernodes</span>
          </label>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {dossier.provenance.truncated && (
            <span className="rounded-md border border-amber-200 bg-amber-50 px-2 py-0.5 text-xs font-medium text-amber-900">
              Capped at {maxNodes} nodes
            </span>
          )}
          {dossier.provenance.supernodesSkipped > 0 && (
            <span className="rounded-md border border-slate-200 bg-slate-100 px-2 py-0.5 text-xs text-slate-700">
              {dossier.provenance.supernodesSkipped} supernode(s) held
            </span>
          )}
        </div>
      </div>

      {exportError && (
        <div className="flex items-start justify-between gap-2 rounded-xl border border-rose-200 bg-rose-50 px-4 py-2.5 text-xs text-rose-800">
          <div>
            <span className="font-semibold">PDF export error:</span>{" "}
            <span className="font-mono">{exportError}</span>
          </div>
          <button
            type="button"
            onClick={() => setExportError(null)}
            className="rounded p-0.5 text-rose-500 hover:bg-rose-100"
            aria-label="Dismiss export error"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      {/* Main Graph Canvas + Explanations/Inspector */}
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
        <div className="h-[580px] overflow-hidden rounded-xl border border-slate-200 bg-slate-50 shadow-sm lg:col-span-8">
          <ReactFlow
            key={`${dossier.targetNodeId}-${maxHops}-${maxNodes}-${skipSupernodes}-${includePhoenix}`}
            nodes={nodes}
            edges={edges}
            nodeTypes={NODE_TYPES}
            defaultEdgeOptions={DEFAULT_EDGE_OPTIONS}
            onlyRenderVisibleElements
            fitView
            onNodeClick={handleNodeClick}
            onEdgeClick={handleEdgeClick}
          >
            <Background gap={18} size={1} color="#cbd5e1" />
            <Controls />
            <MiniMap zoomable pannable className="!bg-white" />
          </ReactFlow>
        </div>

        {/* Right Panel: Inspector, Contributors, Phoenix Chains & Export Audit */}
        <div className="flex max-h-[580px] flex-col gap-3 overflow-y-auto lg:col-span-4">
          {/* Selected Node or Edge Inspector */}
          {(selectedEntity || selectedEdge) && (
            <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-sm">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-slate-500">
                  <Layers className="h-3.5 w-3.5" />
                  {selectedEntity
                    ? "Entity Inspector"
                    : "Relationship Inspector"}
                </div>
                <button
                  type="button"
                  onClick={() => {
                    setSelectedEntity(null);
                    setSelectedEdge(null);
                  }}
                  className="rounded p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
                  aria-label="Close inspector"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>

              {selectedEntity && (
                <div className="mt-2.5 space-y-2 text-xs text-slate-700">
                  <div className="text-sm font-bold text-slate-900">
                    {selectedEntity.label}
                  </div>
                  <div className="font-mono text-[11px] text-slate-500">
                    Node #{selectedEntity.nodeId} · {selectedEntity.kind} ·{" "}
                    {selectedEntity.externalKey}
                  </div>
                  {selectedEntity.company && (
                    <div className="space-y-1 rounded-lg bg-slate-50 p-2.5">
                      <div>
                        <span className="font-semibold">Company No:</span>{" "}
                        {selectedEntity.company.companyNumber}
                      </div>
                      {selectedEntity.company.postcode && (
                        <div>
                          <span className="font-semibold">Postcode:</span>{" "}
                          {selectedEntity.company.postcode}
                        </div>
                      )}
                      {selectedEntity.company.incorporatedOn && (
                        <div>
                          <span className="font-semibold">Incorporated:</span>{" "}
                          {selectedEntity.company.incorporatedOn}
                        </div>
                      )}
                      {selectedEntity.company.dissolvedOn && (
                        <div>
                          <span className="font-semibold">Dissolved:</span>{" "}
                          {selectedEntity.company.dissolvedOn}
                        </div>
                      )}
                      {selectedEntity.company.sicCodes.length > 0 && (
                        <div>
                          <span className="font-semibold">SIC Codes:</span>{" "}
                          {selectedEntity.company.sicCodes.join(", ")}
                        </div>
                      )}
                    </div>
                  )}
                  {selectedEntity.person &&
                    (() => {
                      const idv = formatIdvStatus(
                        selectedEntity.person.idvState,
                      );
                      return (
                        <div className="space-y-1.5 rounded-lg bg-slate-50 p-2.5">
                          {selectedEntity.person.nationality && (
                            <div>
                              <span className="font-semibold">
                                Nationality:
                              </span>{" "}
                              {selectedEntity.person.nationality}
                            </div>
                          )}
                          {selectedEntity.person.dobYear && (
                            <div>
                              <span className="font-semibold">DOB:</span>{" "}
                              {selectedEntity.person.dobMonth
                                ? `${String(selectedEntity.person.dobMonth).padStart(2, "0")}/`
                                : ""}
                              {selectedEntity.person.dobYear}
                            </div>
                          )}
                          <div className="flex items-center gap-1.5">
                            <span className="font-semibold">ECCTA IDV:</span>
                            <span
                              className={`inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-semibold ${idv.className}`}
                            >
                              {idv.label}
                            </span>
                          </div>
                          {selectedEntity.person.idvVerifiedOn && (
                            <div>
                              <span className="font-semibold">
                                Verified On:
                              </span>{" "}
                              <span className="font-mono">
                                {selectedEntity.person.idvVerifiedOn}
                              </span>
                            </div>
                          )}
                        </div>
                      );
                    })()}
                </div>
              )}

              {selectedEdge && (
                <div className="mt-2.5 space-y-1.5 text-xs text-slate-700">
                  <div className="font-mono font-semibold text-slate-900">
                    {dossier.entities[String(selectedEdge.src)]?.label ??
                      selectedEdge.src}{" "}
                    →{" "}
                    {dossier.entities[String(selectedEdge.dst)]?.label ??
                      selectedEdge.dst}
                  </div>
                  <div>
                    <span className="font-semibold">Type:</span>{" "}
                    {selectedEdge.kind}
                  </div>
                  <div>
                    <span className="font-semibold">Status:</span>{" "}
                    {selectedEdge.active ? "Active" : "Ceased / Historical"}
                  </div>
                  <div>
                    <span className="font-semibold">Confidence:</span>{" "}
                    {selectedEdge.confidence}%
                  </div>
                  <div>
                    <span className="font-semibold">Window:</span>{" "}
                    {formatYearRange(
                      selectedEdge.fromYear,
                      selectedEdge.toYear,
                    )}
                  </div>
                </div>
              )}
            </div>
          )}

          {/* PPR Risk Contributors */}
          <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-sm">
            <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-slate-500">
              <GitBranch className="h-3.5 w-3.5" />
              Top PPR Risk Contributors ({dossier.pprContributors.length})
            </div>

            {dossier.pprContributors.length === 0 ? (
              <p className="mt-2 text-xs text-slate-500">
                No risk-seeded contributors found within 6 hops.
              </p>
            ) : (
              <div className="mt-2.5 space-y-2">
                {dossier.pprContributors.map((c, idx) => {
                  const active =
                    highlight.kind === "ppr" && highlight.index === idx;
                  const seedLabel =
                    dossier.entities[String(c.seedNodeId)]?.label ??
                    `Node #${c.seedNodeId}`;
                  return (
                    <button
                      key={`${c.seedNodeId}-${idx}`}
                      type="button"
                      onClick={() =>
                        setHighlight(
                          active
                            ? { kind: "none" }
                            : { kind: "ppr", index: idx },
                        )
                      }
                      className={`w-full rounded-lg border p-2.5 text-left text-xs transition ${
                        active
                          ? "border-amber-500 bg-amber-50"
                          : "border-slate-200 bg-white hover:bg-slate-50"
                      }`}
                    >
                      <div className="flex items-center justify-between font-semibold text-slate-900">
                        <span className="truncate">{seedLabel}</span>
                        <span className="ml-2 shrink-0 font-mono text-amber-700">
                          {c.sharePct.toFixed(1)}%
                        </span>
                      </div>
                      <div className="mt-1 font-mono text-[11px] text-slate-500">
                        {c.hops} hop(s) · {c.pathNodeIds.join(" → ")}
                      </div>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          {/* Phoenix Chains */}
          {dossier.phoenix && (
            <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-sm">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-slate-500">
                  <Flame className="h-3.5 w-3.5 text-orange-600" />
                  Phoenix Chains ({dossier.phoenix.chains.length})
                </div>
                <span className="font-mono text-[11px] text-slate-500">
                  {dossier.phoenix.distinctDistressedAncestors} distressed
                  ancestor(s)
                </span>
              </div>

              {dossier.phoenix.chains.length === 0 ? (
                <p className="mt-2 text-xs text-slate-500">
                  No 4–6 hop distressed ancestor chains detected.
                </p>
              ) : (
                <div className="mt-2.5 space-y-2">
                  {dossier.phoenix.chains.map((ch, idx) => {
                    const active =
                      highlight.kind === "phoenix" && highlight.index === idx;
                    const ancLabel =
                      dossier.entities[String(ch.ancestorCompanyId)]?.label ??
                      `Company #${ch.ancestorCompanyId}`;
                    return (
                      <button
                        key={`${ch.ancestorCompanyId}-${ch.hops}-${idx}`}
                        type="button"
                        onClick={() =>
                          setHighlight(
                            active
                              ? { kind: "none" }
                              : { kind: "phoenix", index: idx },
                          )
                        }
                        className={`w-full rounded-lg border p-2.5 text-left text-xs transition ${
                          active
                            ? "border-amber-500 bg-amber-50"
                            : "border-slate-200 bg-white hover:bg-slate-50"
                        }`}
                      >
                        <div className="flex items-center justify-between font-semibold text-slate-900">
                          <span className="truncate">{ancLabel}</span>
                          <span className="ml-2 shrink-0 font-mono text-orange-700">
                            score {ch.boostedScore.toFixed(2)}
                          </span>
                        </div>
                        <div className="mt-1 flex flex-wrap gap-2 font-mono text-[11px] text-slate-500">
                          <span>{ch.hops} hops</span>
                          {ch.sicDivisionMatch && <span>SIC match</span>}
                          {ch.postcodePrefixMatch && (
                            <span>Postcode match</span>
                          )}
                        </div>
                        <div className="mt-1 truncate font-mono text-[10px] text-slate-400">
                          {ch.pathNodeIds.join(" → ")}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {/* Export Audit Trail (PostgreSQL 18 SHA-256 Provenance) */}
          <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-sm">
            <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-slate-500">
              <FileCheck2 className="h-3.5 w-3.5 text-slate-600" />
              Export Audit Log ({exports.length})
            </div>

            {exports.length === 0 ? (
              <p className="mt-2 text-xs text-slate-500">
                No PDF/A-2u exports recorded for this entity yet.
              </p>
            ) : (
              <div className="mt-2.5 space-y-2">
                {exports.slice(0, 5).map((rec) => {
                  const isCopied = copiedSha === rec.pdfSha256;
                  return (
                    <div
                      key={rec.exportId}
                      className="rounded-lg border border-slate-200 bg-slate-50 p-2.5 text-xs"
                    >
                      <div className="flex items-center justify-between gap-2 font-mono text-[11px] text-slate-700">
                        <span className="font-semibold uppercase">
                          PDF/{rec.pdfStandard} · {rec.maxHops}h
                        </span>
                        <span className="text-slate-500">
                          {formatBytes(rec.pdfSizeBytes)}
                        </span>
                      </div>
                      <div className="mt-1 flex items-center justify-between gap-1.5 font-mono text-[10px] text-slate-500">
                        <span
                          className="truncate"
                          title={`SHA-256: ${rec.pdfSha256}`}
                        >
                          sha256: {rec.pdfSha256.slice(0, 16)}…
                        </span>
                        <button
                          type="button"
                          onClick={() => void handleCopySha(rec.pdfSha256)}
                          className="inline-flex shrink-0 items-center gap-1 rounded border border-slate-200 bg-white px-1.5 py-0.5 text-[10px] text-slate-600 hover:bg-slate-100"
                          title="Copy full SHA-256 hash"
                        >
                          {isCopied ? (
                            <>
                              <Check className="h-2.5 w-2.5 text-emerald-600" />
                              Copied
                            </>
                          ) : (
                            <>
                              <Copy className="h-2.5 w-2.5" />
                              Copy
                            </>
                          )}
                        </button>
                      </div>
                      <div className="mt-1 font-mono text-[10px] text-slate-400">
                        {new Date(rec.createdAt).toLocaleString()} · #
                        {rec.exportId.slice(0, 8)}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
