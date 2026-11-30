import React, { useCallback, useEffect, useState } from "react";
import { ReactFlowProvider } from "@xyflow/react";
import { Bell } from "lucide-react";
import { AlertDrawer } from "./components/AlertDrawer";
import { CompanySearchBar } from "./components/CompanySearchBar";
import { RiskDossierViewer } from "./components/RiskDossierViewer";
import { WatchlistButton } from "./components/WatchlistButton";
import type { WatchlistItemDto } from "./types/dossier";

export function App() {
  const [selectedCompany, setSelectedCompany] = useState<string>("00000042");
  const [maxHops, setMaxHops] = useState<number>(2);
  const [includePhoenix, setIncludePhoenix] = useState<boolean>(true);
  const [watchlist, setWatchlist] = useState<WatchlistItemDto[]>([]);
  const [drawerOpen, setDrawerOpen] = useState<boolean>(false);
  const [unreadAlerts, setUnreadAlerts] = useState<number>(0);

  const refreshWatchlist = useCallback(() => {
    fetch("/api/v1/watchlist")
      .then((res) => (res.ok ? res.json() : []))
      .then((rows: WatchlistItemDto[]) => setWatchlist(rows))
      .catch(() => {});
  }, []);

  useEffect(() => {
    refreshWatchlist();
  }, [refreshWatchlist]);

  const isWatched = watchlist.some(
    (item) =>
      item.companyNumber.toUpperCase() === selectedCompany.trim().toUpperCase(),
  );

  return (
    <main className="mx-auto max-w-7xl space-y-5 p-6">
      <header className="flex flex-wrap items-center justify-between gap-4">
        <div>
          <h1 className="text-xl font-bold tracking-tight text-slate-900">
            mornoom — Corporate Risk Graph
          </h1>
          <p className="text-xs text-slate-500">
            Search by UK company name or number to inspect multi-hop links, PPR
            contributors, and phoenix chains.
          </p>
        </div>

        <div className="flex items-center gap-3 text-xs text-slate-700">
          <label className="flex items-center gap-1.5">
            <span>Hops</span>
            <select
              value={maxHops}
              onChange={(e) => setMaxHops(Number(e.target.value))}
              className="rounded-lg border border-slate-300 bg-white px-2 py-1.5 font-mono"
            >
              <option value={1}>1</option>
              <option value={2}>2</option>
              <option value={3}>3</option>
              <option value={4}>4</option>
            </select>
          </label>

          <label className="flex cursor-pointer items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5">
            <input
              type="checkbox"
              checked={includePhoenix}
              onChange={(e) => setIncludePhoenix(e.target.checked)}
              className="rounded border-slate-300"
            />
            <span>Phoenix chains</span>
          </label>

          <WatchlistButton
            companyNumber={selectedCompany}
            isWatched={isWatched}
            onToggled={() => refreshWatchlist()}
          />

          <button
            type="button"
            onClick={() => setDrawerOpen(true)}
            className="relative inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-3 py-1.5 font-medium text-slate-800 hover:bg-slate-50"
          >
            <Bell className="h-3.5 w-3.5" />
            <span>Alerts</span>
            {unreadAlerts > 0 && (
              <span className="rounded-full bg-rose-600 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-white">
                {unreadAlerts}
              </span>
            )}
          </button>
        </div>
      </header>

      <CompanySearchBar
        initialValue={selectedCompany}
        onSelectCompany={(companyNumber) => setSelectedCompany(companyNumber)}
      />

      <ReactFlowProvider>
        <RiskDossierViewer
          companyNumber={selectedCompany}
          maxHops={maxHops}
          includePhoenix={includePhoenix}
        />
      </ReactFlowProvider>

      <AlertDrawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        onSelectCompany={(companyNumber) => setSelectedCompany(companyNumber)}
        onUnreadCountChange={setUnreadAlerts}
      />
    </main>
  );
}

export default App;
