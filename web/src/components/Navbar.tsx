import { Bookmark, Clock, Film, Tv, Heart, Download, Puzzle, Search, Settings } from "lucide-react";
import { NavLink } from "react-router-dom";
import { normalizeProviderKey, PROVIDERS } from "../utils/format";

interface NavbarProps {
  viewer: boolean;
  activeProvider: string;
  onChangeProvider: (provider: string) => void;
  onOpenSearch: () => void;
  onOpenSettings: () => void;
  activeDownloadCount: number;
}

export function Navbar({
  viewer,
  activeProvider,
  onChangeProvider,
  onOpenSearch,
  onOpenSettings,
  activeDownloadCount,
}: NavbarProps) {
  const normalizedActive = normalizeProviderKey(activeProvider);
  const navClass = ({ isActive }: { isActive: boolean }) =>
    `flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full px-2.5 py-1.5 text-xs font-medium transition-colors xl:px-3.5 xl:text-sm ${
      isActive
        ? "bg-white/15 text-white"
        : "text-[#A1A1AA] hover:bg-white/5 hover:text-white"
    }`;

  return (
    <header className="sticky top-0 z-40 border-b border-[#1F1F23] bg-[#0B0B0F]/85 backdrop-blur-xl">
      <div className="mx-auto flex max-w-[1600px] items-center justify-between gap-3 px-4 py-3 sm:px-5">
        <div className="flex min-w-0 items-center gap-3 xl:gap-6">
          <NavLink to="/" className="flex items-center gap-2.5">
            <span className="flex h-8 w-8 items-center justify-center rounded-lg bg-[#E50914] font-display text-lg font-extrabold tracking-tight text-white shadow-lg shadow-[#E50914]/30">
              M
            </span>
            <div className="hidden leading-none min-[380px]:block">
              <span className="font-display text-base font-bold tracking-wide text-white">
                MOVIEBOX
              </span>
              <span className="ml-1.5 rounded bg-white/10 px-1.5 py-0.5 font-mono-tech text-[10px] font-semibold uppercase tracking-wider text-[#E50914]">
                STREAM
              </span>
            </div>
          </NavLink>

          <nav className="hidden items-center gap-1 md:flex">
            <NavLink to="/" end className={navClass}>
              <Film className="h-4 w-4" />
              Home
            </NavLink>
            <NavLink to="/live" className={navClass}>
              <Tv className="h-4 w-4" />
              Live TV
            </NavLink>
            <NavLink to="/favorites" className={navClass}>
              <Heart className="h-4 w-4" />
              Favorites
            </NavLink>
            <NavLink to="/lists" className={navClass}>
              <Bookmark className="h-4 w-4" />
              Lists
            </NavLink>
            <NavLink to="/history" className={navClass}>
              <Clock className="h-4 w-4" />
              History
            </NavLink>
            {!viewer && <>
              <NavLink to="/downloads" className={navClass}>
                <Download className="h-4 w-4" />
                Downloads
                {activeDownloadCount > 0 && (
                  <span className="ml-1 rounded-full bg-[#E50914] px-1.5 py-0.5 text-[10px] font-bold text-white">
                    {activeDownloadCount}
                  </span>
                )}
              </NavLink>
              <NavLink to="/addons" className={navClass}>
                <Puzzle className="h-4 w-4" />
                Addons
              </NavLink>
            </>}
          </nav>
        </div>

        <div className="flex shrink-0 items-center gap-2 sm:gap-3">
          <div className="hidden items-center rounded-full border border-[#26262E] bg-[#131317] p-0.5 2xl:flex">
            {PROVIDERS.map((p) => (
              <button
                key={p.id}
                type="button"
                onClick={() => onChangeProvider(p.id)}
                className={`rounded-full px-3 py-1 text-xs font-medium transition-all ${
                  normalizedActive === p.id
                    ? "bg-[#E50914] text-white shadow-sm"
                    : "text-[#A1A1AA] hover:text-white"
                }`}
              >
                {p.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            aria-label="Search titles"
            onClick={onOpenSearch}
            className="flex shrink-0 items-center gap-2 whitespace-nowrap rounded-full border border-[#26262E] bg-[#131317] px-3 py-1.5 text-sm text-[#A1A1AA] transition-colors hover:border-white/25 hover:text-white"
          >
            <Search className="h-4 w-4" />
            <span className="hidden xl:inline">Search titles...</span>
            <kbd className="hidden rounded bg-white/10 px-1.5 py-0.5 font-mono-tech text-[10px] text-[#A1A1AA] xl:inline">
              ⌘K
            </kbd>
          </button>

          <button
            type="button"
            onClick={onOpenSettings}
            aria-label="Open Settings"
            className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full border border-[#26262E] bg-[#131317] text-[#A1A1AA] transition-colors hover:border-white/25 hover:text-white"
          >
            <Settings className="h-4 w-4" />
          </button>
        </div>
      </div>
    </header>
  );
}
