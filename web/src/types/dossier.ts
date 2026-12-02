export type RiskBand = "low" | "elevated" | "high" | "critical";
export type EntityKind = "company" | "person" | "address" | "other";

export interface RiskSummaryDto {
  networkPprScore100: number;
  riskBand: RiskBand;
  nearestRiskHops: number | null;
}

export interface RiskContributor {
  seedNodeId: number;
  hops: number;
  sharePct: number;
  pathNodeIds: number[];
}

export interface PhoenixChainDto {
  ancestorCompanyId: number;
  hops: number;
  boostedScore: number;
  pathNodeIds: number[];
  sicDivisionMatch: boolean;
  postcodePrefixMatch: boolean;
}

export interface PhoenixSummaryDto {
  distinctDistressedAncestors: number;
  chains: PhoenixChainDto[];
}

export interface EntityFlagsDto {
  active: boolean;
  insolvent: boolean;
  sanctioned: boolean;
  disqualified: boolean;
  supernode: boolean;
}

export interface CompanyDetailDto {
  companyNumber: string;
  postcode: string | null;
  incorporatedOn: string | null;
  dissolvedOn: string | null;
  sicCodes: number[];
}

export interface PersonDetailDto {
  dobYear: number | null;
  dobMonth: number | null;
  nationality: string | null;
  idvState:
    | "no_info_returned"
    | "verification_shown"
    | "verification_ended"
    | string;
  idvVerifiedOn: string | null;
}

export interface DossierEntityDto {
  nodeId: number;
  kind: EntityKind | string;
  externalKey: string;
  label: string;
  degree: number;
  flags: EntityFlagsDto;
  company: CompanyDetailDto | null;
  person: PersonDetailDto | null;
}

export interface DossierEdgeDto {
  src: number;
  dst: number;
  kind: "officer_of" | "psc_of" | "registered_at" | "possible_match" | string;
  active: boolean;
  corporate: boolean;
  confidence: number;
  fromYear: number | null;
  toYear: number | null;
}

export interface ProvenanceDto {
  traversalMs: number;
  snapshotWatermarkSeq: number;
  generatedAt: string;
  truncated: boolean;
  supernodesSkipped: number;
}

export interface CompanyRiskDossierDto {
  targetNodeId: number;
  riskSummary: RiskSummaryDto;
  nearestRiskPath: number[] | null;
  pprContributors: RiskContributor[];
  phoenix: PhoenixSummaryDto | null;
  entities: Record<string, DossierEntityDto>;
  edges: DossierEdgeDto[];
  provenance: ProvenanceDto;
}

export interface CompanySearchHitDto {
  nodeId: number;
  companyNumber: string;
  companyName: string;
  postcode: string | null;
  active: boolean;
  insolvent: boolean;
  sanctioned: boolean;
  pprScore100: number;
}

export interface WatchlistItemDto {
  companyNumber: string;
  companyName: string;
  nodeId: number;
  pprScore100: number;
  note: string | null;
  createdAt: string;
}

export interface ToggleWatchlistResponseDto {
  companyNumber: string;
  watched: boolean;
}

export interface RiskAlertDto {
  alertId: number;
  companyNumber: string;
  companyName: string;
  severity: "low" | "elevated" | "high" | "critical" | string;
  title: string;
  detail: string;
  pprScore100: number;
  isRead: boolean;
  createdAt: string;
}
