import React, { useEffect, useState } from "react";
import { Bell, Check, Radio, X } from "lucide-react";
import type { RiskAlertDto } from "../types/dossier";

interface AlertDrawerProps {
  open: boolean;
  onClose: () => void;
  onSelectCompany: (companyNumber: string) => void;
  onUnreadCountChange?: (count: number) => void;
}

export const AlertDrawer: React.FC<AlertDrawerProps> = ({
  open,
  onClose,
  onSelectCompany,
  onUnreadCountChange,
}) => {
  const [alerts, setAlerts] = useState<RiskAlertDto[]>([]);
  const [connected, setConnected] = useState<boolean>(false);

  useEffect(() => {
    const unread = alerts.filter((a) => !a.isRead).length;
    onUnreadCountChange?.(unread);
  }, [alerts, onUnreadCountChange]);

  useEffect(() => {
    let cancelled = false;

    fetch("/api/v1/alerts?limit=30")
      .then((res) => (res.ok ? res.json() : []))
      .then((rows: RiskAlertDto[]) => {
        if (!cancelled) setAlerts(rows);
      })
      .catch(() => {});

    const es = new EventSource("/api/v1/alerts/stream");
    es.onopen = () => {
      if (!cancelled) setConnected(true);
    };
    es.onerror = () => {
      if (!cancelled) setConnected(false);
    };
    es.addEventListener("risk_alert", (evt: MessageEvent) => {
      try {
        const incoming = JSON.parse(evt.data) as RiskAlertDto;
        if (cancelled) return;
        setAlerts((prev) => {
          if (prev.some((x) => x.alertId === incoming.alertId)) return prev;
          return [incoming, ...prev];
        });
      } catch {
        // Ignore malformed frame
      }
    });

    return () => {
      cancelled = true;
      es.close();
    };
  }, []);

  const markRead = async (alertId: number) => {
    setAlerts((prev) =>
      prev.map((a) => (a.alertId === alertId ? { ...a, isRead: true } : a)),
    );
    await fetch(`/api/v1/alerts/${alertId}/read`, { method: "POST" }).catch(
      () => {},
    );
  };

  if (!open) return null;

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-slate-900/30 backdrop-blur-[1px]">
      <aside className="flex h-full w-full max-w-md flex-col border-l border-slate-200 bg-white shadow-2xl">
        <div className="flex items-center justify-between border-b border-slate-200 px-4 py-3.5">
          <div className="flex items-center gap-2">
            <Bell className="h-4 w-4 text-slate-700" />
            <h2 className="text-sm font-bold text-slate-900">
              Live Risk Alerts
            </h2>
            <span
              className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10px] ${
                connected
                  ? "bg-emerald-100 text-emerald-800"
                  : "bg-slate-100 text-slate-500"
              }`}
            >
              <Radio className="h-2.5 w-2.5" />
              {connected ? "SSE LIVE" : "RECONNECTING"}
            </span>
          </div>

          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700"
            aria-label="Close alerts drawer"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 divide-y divide-slate-100 overflow-y-auto">
          {alerts.length === 0 ? (
            <div className="p-6 text-center text-xs text-slate-500">
              No risk alerts yet. Insert a row into{" "}
              <code className="font-mono">risk_alerts</code> in PostgreSQL 18 to
              test live SSE push.
            </div>
          ) : (
            alerts.map((alert) => (
              <div
                key={alert.alertId}
                className={`space-y-1.5 p-4 text-xs ${
                  alert.isRead ? "bg-white opacity-75" : "bg-amber-50/40"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="font-semibold text-slate-900">
                    {alert.title}
                  </div>
                  <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] uppercase text-slate-700">
                    {alert.severity}
                  </span>
                </div>

                <p className="text-slate-600">{alert.detail}</p>

                <div className="flex items-center justify-between pt-1 font-mono text-[11px] text-slate-500">
                  <button
                    type="button"
                    onClick={() => {
                      onSelectCompany(alert.companyNumber);
                      onClose();
                    }}
                    className="font-semibold text-sky-700 hover:underline"
                  >
                    {alert.companyNumber} · {alert.companyName}
                  </button>

                  {!alert.isRead && (
                    <button
                      type="button"
                      onClick={() => markRead(alert.alertId)}
                      className="inline-flex items-center gap-1 rounded border border-slate-200 bg-white px-2 py-0.5 text-[10px] text-slate-700 hover:bg-slate-50"
                    >
                      <Check className="h-3 w-3" />
                      Mark read
                    </button>
                  )}
                </div>
              </div>
            ))
          )}
        </div>
      </aside>
    </div>
  );
};
