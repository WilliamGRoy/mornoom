import React, { memo } from "react";
import { Handle, Position, type Node, type NodeProps } from "@xyflow/react";
import { Building2, MapPin, ShieldAlert, User } from "lucide-react";
import type { DossierEntityDto, RiskBand } from "../types/dossier";

export interface EntityNodeData extends Record<string, unknown> {
  entity: DossierEntityDto;
  hop: number;
  isTarget: boolean;
  targetRiskBand?: RiskBand;
  isHighlighted: boolean;
  isDimmed: boolean;
}

export type EntityFlowNode = Node<EntityNodeData, "entity">;

function getIdvBadge(idvState?: string, verifiedOn?: string | null) {
  switch (idvState) {
    case "verification_shown":
      return {
        label: verifiedOn ? `IDV VERIFIED (${verifiedOn})` : "IDV VERIFIED",
        title: verifiedOn
          ? `ECCTA identity verification recorded on ${verifiedOn}`
          : "ECCTA identity verification shown on Companies House register",
        className: "border-emerald-200 bg-emerald-50 text-emerald-700",
      };
    case "verification_ended":
      return {
        label: "IDV ENDED",
        title:
          "ECCTA identity verification period ended on Companies House register",
        className: "border-amber-200 bg-amber-50 text-amber-800",
      };
    case "no_info_returned":
      return {
        label: "IDV NO INFO",
        title: "No ECCTA identity verification information returned",
        className: "border-slate-200 bg-slate-100 text-slate-600",
      };
    default:
      return null;
  }
}

function EntityNodeComponent({ data, selected }: NodeProps<EntityFlowNode>) {
  const { entity, hop, isTarget, targetRiskBand, isHighlighted, isDimmed } =
    data;
  const { flags } = entity;

  const hasCriticalRisk = flags.sanctioned || flags.disqualified;
  const hasInsolvency = flags.insolvent;
  const hasPropagatedRisk =
    isTarget && (targetRiskBand === "critical" || targetRiskBand === "high");

  const borderClass = selected
    ? "border-sky-600 ring-2 ring-sky-500/30"
    : isHighlighted
      ? "border-amber-500 ring-2 ring-amber-400/40"
      : hasCriticalRisk || (isTarget && targetRiskBand === "critical")
        ? "border-rose-500 bg-rose-50/50"
        : hasInsolvency || (isTarget && targetRiskBand === "high")
          ? "border-orange-400 bg-orange-50/40"
          : isTarget
            ? "border-slate-900 bg-slate-50"
            : "border-slate-200 bg-white";

  const KindIcon =
    entity.kind === "company"
      ? Building2
      : entity.kind === "person"
        ? User
        : MapPin;

  const subline = entity.company?.companyNumber
    ? `CH ${entity.company.companyNumber}${entity.company.postcode ? ` · ${entity.company.postcode}` : ""}`
    : entity.person
      ? [
          entity.person.nationality,
          entity.person.dobYear
            ? `DOB ${entity.person.dobMonth ? `${String(entity.person.dobMonth).padStart(2, "0")}/` : ""}${entity.person.dobYear}`
            : null,
        ]
          .filter(Boolean)
          .join(" · ") || entity.externalKey
      : entity.externalKey;

  const idvBadge = entity.person
    ? getIdvBadge(entity.person.idvState, entity.person.idvVerifiedOn)
    : null;

  return (
    <div
      className={`w-64 rounded-lg border px-3 py-2.5 shadow-sm transition-all duration-150 ${borderClass} ${
        isDimmed ? "opacity-35" : "opacity-100"
      }`}
    >
      <Handle
        type="target"
        position={Position.Left}
        className="!h-2.5 !w-2.5 !border-2 !border-white !bg-slate-400"
      />

      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md bg-slate-100 text-slate-700">
            <KindIcon className="h-4 w-4" />
          </div>
          <div className="min-w-0">
            <div
              className="truncate text-xs font-semibold text-slate-900"
              title={entity.label}
            >
              {entity.label}
            </div>
            <div className="truncate font-mono text-[10px] text-slate-500">
              {subline}
            </div>
          </div>
        </div>

        <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] font-medium text-slate-600">
          {isTarget ? "TARGET" : `H${hop}`}
        </span>
      </div>

      <div className="mt-2 flex flex-wrap items-center gap-1">
        {flags.sanctioned && (
          <span className="inline-flex items-center gap-0.5 rounded bg-rose-100 px-1.5 py-0.5 text-[10px] font-semibold text-rose-800">
            <ShieldAlert className="h-2.5 w-2.5" />
            SANCTIONED
          </span>
        )}
        {flags.disqualified && (
          <span className="rounded bg-rose-100 px-1.5 py-0.5 text-[10px] font-semibold text-rose-800">
            DISQUALIFIED
          </span>
        )}
        {flags.insolvent && (
          <span className="rounded bg-orange-100 px-1.5 py-0.5 text-[10px] font-semibold text-orange-800">
            INSOLVENT
          </span>
        )}
        {flags.supernode && (
          <span className="rounded bg-amber-100 px-1.5 py-0.5 text-[10px] font-semibold text-amber-900">
            SUPERNODE ({entity.degree})
          </span>
        )}
        {!flags.active && entity.kind === "company" && (
          <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] font-medium text-slate-600">
            INACTIVE
          </span>
        )}
        {flags.active &&
          !hasCriticalRisk &&
          !hasInsolvency &&
          entity.kind === "company" && (
            <span
              className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                hasPropagatedRisk
                  ? "bg-slate-100 text-slate-700"
                  : "bg-emerald-50 text-emerald-700"
              }`}
            >
              ACTIVE
            </span>
          )}
        {hasPropagatedRisk && (
          <span
            className={`rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ${
              targetRiskBand === "critical"
                ? "bg-rose-100 text-rose-800"
                : "bg-orange-100 text-orange-800"
            }`}
          >
            NETWORK {targetRiskBand}
          </span>
        )}
        {idvBadge && (
          <span
            className={`inline-flex items-center rounded border px-1.5 py-0.5 text-[10px] font-semibold ${idvBadge.className}`}
            title={idvBadge.title}
          >
            {idvBadge.label}
          </span>
        )}
      </div>

      <Handle
        type="source"
        position={Position.Right}
        className="!h-2.5 !w-2.5 !border-2 !border-white !bg-slate-400"
      />
    </div>
  );
}

export const EntityNode = memo(EntityNodeComponent);
