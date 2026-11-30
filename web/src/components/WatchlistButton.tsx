import React, { useState } from "react";
import { Bookmark, BookmarkCheck, Loader2 } from "lucide-react";
import type { ToggleWatchlistResponseDto } from "../types/dossier";

interface WatchlistButtonProps {
  companyNumber: string;
  isWatched: boolean;
  onToggled: (companyNumber: string, watched: boolean) => void;
}

export const WatchlistButton: React.FC<WatchlistButtonProps> = ({
  companyNumber,
  isWatched,
  onToggled,
}) => {
  const [saving, setSaving] = useState(false);

  const handleToggle = async () => {
    if (saving || !companyNumber.trim()) return;
    setSaving(true);
    try {
      const res = await fetch(
        `/api/v1/watchlist/${encodeURIComponent(companyNumber.trim())}/toggle`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ note: null }),
        },
      );
      if (!res.ok) return;
      const data = (await res.json()) as ToggleWatchlistResponseDto;
      onToggled(data.companyNumber, data.watched);
    } finally {
      setSaving(false);
    }
  };

  return (
    <button
      type="button"
      onClick={handleToggle}
      disabled={saving}
      className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition ${
        isWatched
          ? "border-sky-600 bg-sky-600 text-white hover:bg-sky-700"
          : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50"
      }`}
    >
      {saving ? (
        <Loader2 className="h-3.5 w-3.5 animate-spin" />
      ) : isWatched ? (
        <BookmarkCheck className="h-3.5 w-3.5" />
      ) : (
        <Bookmark className="h-3.5 w-3.5" />
      )}
      {isWatched ? "Watching" : "Watch Company"}
    </button>
  );
};
