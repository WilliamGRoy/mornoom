import React, { useEffect, useRef, useState } from "react";
import { Building2, Loader2, Search, X } from "lucide-react";
import type { CompanySearchHitDto } from "../types/dossier";

interface CompanySearchBarProps {
  initialValue?: string;
  onSelectCompany: (companyNumber: string) => void;
  placeholder?: string;
  limit?: number;
}

export const CompanySearchBar: React.FC<CompanySearchBarProps> = ({
  initialValue = "",
  onSelectCompany,
  placeholder = "Search UK company name or number (e.g. mornoom test co 42 or 00000042)...",
  limit = 8,
}) => {
  const [query, setQuery] = useState<string>(initialValue);
  const [hits, setHits] = useState<CompanySearchHitDto[]>([]);
  const [loading, setLoading] = useState<boolean>(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<boolean>(false);
  const [activeIndex, setActiveIndex] = useState<number>(-1);

  const containerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setQuery(initialValue);
  }, [initialValue]);

  useEffect(() => {
    const handleOutsideClick = (event: MouseEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setOpen(false);
        setActiveIndex(-1);
      }
    };
    document.addEventListener("mousedown", handleOutsideClick);
    return () => document.removeEventListener("mousedown", handleOutsideClick);
  }, []);

  useEffect(() => {
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      setHits([]);
      setError(null);
      setLoading(false);
      setActiveIndex(-1);
      return;
    }

    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      setLoading(true);
      setError(null);

      const params = new URLSearchParams({
        q: trimmed,
        limit: String(limit),
      });

      fetch(`/api/v1/companies/search?${params.toString()}`, {
        signal: controller.signal,
      })
        .then(async (res) => {
          if (!res.ok) {
            const text = await res.text();
            throw new Error(text || `HTTP ${res.status}`);
          }
          return (await res.json()) as CompanySearchHitDto[];
        })
        .then((data: CompanySearchHitDto[]) => {
          setHits(data);
          setOpen(true);
          setActiveIndex(data.length > 0 ? 0 : -1);
        })
        .catch((err: unknown) => {
          if ((err as Error).name !== "AbortError") {
            setError((err as Error).message || "Search failed");
            setOpen(true);
          }
        })
        .finally(() => {
          if (!controller.signal.aborted) {
            setLoading(false);
          }
        });
    }, 180);

    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [query, limit]);

  const chooseHit = (hit: CompanySearchHitDto) => {
    setQuery(hit.companyNumber);
    setOpen(false);
    setActiveIndex(-1);
    onSelectCompany(hit.companyNumber);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (!open || hits.length === 0) {
      if (e.key === "Enter" && query.trim().length >= 2) {
        e.preventDefault();
        onSelectCompany(query.trim());
      }
      return;
    }

    if (e.key === "ArrowDown") {
      e.preventDefault();
      setActiveIndex((prev) => (prev + 1) % hits.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setActiveIndex((prev) => (prev <= 0 ? hits.length - 1 : prev - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      const chosen = hits[activeIndex] ?? hits[0];
      if (chosen) chooseHit(chosen);
    } else if (e.key === "Escape") {
      setOpen(false);
      setActiveIndex(-1);
    }
  };

  return (
    <div ref={containerRef} className="relative w-full max-w-2xl">
      <div className="relative flex items-center">
        <Search className="pointer-events-none absolute left-3 h-4 w-4 text-slate-400" />
        <input
          type="text"
          value={query}
          onFocus={() => {
            if (hits.length > 0 || error) setOpen(true);
          }}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={handleKeyDown}
          placeholder={placeholder}
          aria-label="Search companies by name or company number"
          className="w-full rounded-xl border border-slate-300 bg-white py-2.5 pl-9 pr-16 text-sm text-slate-900 shadow-sm outline-none transition focus:border-sky-600 focus:ring-2 focus:ring-sky-500/20"
        />

        <div className="absolute right-2.5 flex items-center gap-1.5">
          {loading && (
            <Loader2 className="h-4 w-4 animate-spin text-slate-400" />
          )}
          {query && (
            <button
              type="button"
              onClick={() => {
                setQuery("");
                setHits([]);
                setError(null);
                setOpen(false);
                setActiveIndex(-1);
              }}
              aria-label="Clear search"
              className="rounded-md p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      </div>

      {open && (
        <div className="absolute z-30 mt-1.5 w-full overflow-hidden rounded-xl border border-slate-200 bg-white shadow-lg">
          {error ? (
            <div className="px-3.5 py-2.5 text-xs text-rose-700">{error}</div>
          ) : hits.length === 0 ? (
            <div className="px-3.5 py-2.5 text-xs text-slate-500">
              No matching companies in the local graph.
            </div>
          ) : (
            <ul
              role="listbox"
              className="max-h-80 divide-y divide-slate-100 overflow-y-auto"
            >
              {hits.map((hit, idx) => {
                const isSelected = idx === activeIndex;
                return (
                  <li key={`${hit.nodeId}-${hit.companyNumber}`}>
                    <button
                      type="button"
                      role="option"
                      aria-selected={isSelected}
                      onMouseEnter={() => setActiveIndex(idx)}
                      onClick={() => chooseHit(hit)}
                      className={`flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition ${
                        isSelected ? "bg-sky-50" : "bg-white hover:bg-slate-50"
                      }`}
                    >
                      <div className="flex min-w-0 items-center gap-2.5">
                        <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-100 text-slate-600">
                          <Building2 className="h-4 w-4" />
                        </div>
                        <div className="min-w-0">
                          <div className="truncate text-xs font-semibold text-slate-900">
                            {hit.companyName}
                          </div>
                          <div className="mt-0.5 flex flex-wrap items-center gap-2 font-mono text-[11px] text-slate-500">
                            <span>CH {hit.companyNumber}</span>
                            {hit.postcode && <span>· {hit.postcode}</span>}
                          </div>
                        </div>
                      </div>

                      <div className="flex shrink-0 items-center gap-1.5">
                        {hit.sanctioned && (
                          <span className="rounded bg-rose-100 px-1.5 py-0.5 text-[10px] font-semibold text-rose-800">
                            SANCTIONED
                          </span>
                        )}
                        {hit.insolvent && (
                          <span className="rounded bg-orange-100 px-1.5 py-0.5 text-[10px] font-semibold text-orange-800">
                            INSOLVENT
                          </span>
                        )}
                        {!hit.active && (
                          <span className="rounded bg-slate-100 px-1.5 py-0.5 text-[10px] font-medium text-slate-600">
                            INACTIVE
                          </span>
                        )}
                        <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] font-medium text-slate-700">
                          PPR {hit.pprScore100.toFixed(1)}
                        </span>
                      </div>
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  );
};
