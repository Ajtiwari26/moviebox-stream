export interface CatalogCard {
  id: string;
  provider: string;
  title: string;
  media_type: "movie" | "series" | string;
  year: string | null;
  poster_url: string | null;
  raw_poster_url: string | null;
  rating: string | null;
  quality: string | null;
  progress_pct: number | null;
  progress_seconds?: number | null;
  duration_seconds?: number | null;
  stream_filename?: string | null;
  season: number | null;
  episode: number | null;
}

export interface TvChannelPreview {
  id: string;
  name: string;
  logo: string | null;
  group: string;
  relay_key: string;
}

export interface HomeResponse {
  hero: CatalogCard | null;
  continue_watching: CatalogCard[];
  trending: CatalogCard[];
  top_rated: CatalogCard[];
  popular: CatalogCard[];
  live_channels: TvChannelPreview[];
  warning: string | null;
}

export interface Episode {
  id?: string | null;
  title?: string | null;
  season: number;
  number: number;
  overview?: string | null;
  duration?: string | null;
}

export interface Season {
  number: number;
  title?: string | null;
  episodes: Episode[];
}

export interface AudioDubOption {
  subject_id: string;
  language: string;
  label: string;
}

export interface MediaDetails {
  id: { provider: string; value: string };
  title: string;
  media_type: "Movie" | "Series" | string;
  year: string | null;
  description: string | null;
  tagline: string | null;
  imdb_rating: string | null;
  director: string | null;
  stars: string | null;
  prints: string | null;
  audios: string | null;
  poster_url: string | null;
  duration: string | null;
  genres: string[];
  seasons: Season[];
  dubs: AudioDubOption[];
}

export interface ResumeHint {
  season: number;
  episode: number;
  progress_seconds: number;
  duration_seconds: number | null;
  progress_pct: number | null;
  completed?: boolean;
}

export interface TitleDetailsResponse {
  details: MediaDetails;
  poster_proxy_url: string | null;
  is_favorite: boolean;
  resume: ResumeHint | null;
}

export interface StreamOption {
  release_key: string;
  provider: string;
  filename: string;
  quality: string;
  codec: string | null;
  language: string | null;
  size_bytes: number | null;
  source_label: string;
  is_preview_sample: boolean;
  requires_resolve: boolean;
  relay_url: string | null;
}

export interface SubtitleOption {
  id: string;
  name: string;
  format: string;
  vtt_url: string;
  ass_url: string | null;
}

export interface StreamsResponse {
  streams: StreamOption[];
  subtitles: SubtitleOption[];
  warning: string | null;
}

export interface AudioTrackInfo {
  index: number;
  language: string;
  title: string;
  codec: string;
}

export interface PreparePlayRequest {
  release_key?: string;
  fallback_release_keys?: string[];
  preferred_stream_filename?: string;
  tv_relay_key?: string;
  download_id?: string;
  provider?: string;
  subject_id?: string;
  title?: string;
  cover_url?: string | null;
  is_series?: boolean;
  release_year?: string | null;
  season?: number;
  episode?: number;
  duration_hint_secs?: number;
  start_secs?: number;
  quality_mode?: "adaptive" | "original";
}

export interface SkipSegment {
  kind: "intro" | "recap" | "outro" | "post_credits" | string;
  start_secs: number;
  end_secs: number;
  source: string;
}

export interface PreparePlayResponse {
  session_id: string;
  mode: "shaka" | "hls_transcode";
  play_url: string;
  duration_secs: number | null;
  is_preview_sample: boolean;
  start_offset_secs: number;
  resume_position_secs?: number | null;
  generation?: number | null;
  processing_mode?: "copy" | "transcode" | "direct" | string | null;
  source_height?: number | null;
  hls_heights?: number[];
  quality_mode?: "adaptive" | "original" | string | null;
  audio_tracks: AudioTrackInfo[];
  embedded_subtitles: SubtitleOption[];
  skip_segments?: SkipSegment[];
  thumb_job_id: string | null;
  thumbnails_vtt_url: string | null;
  source_label?: string;
  active_release_key?: string | null;
  fallback_notice?: string | null;
}

export interface PlayerStatusResponse {
  session_id: string;
  generation?: number;
  start_offset_secs: number;
  generated_until_secs: number;
  finished: boolean;
  child_exited?: boolean;
}

export interface HistoryItem {
  provider: string;
  subject_id: string;
  title: string;
  cover_url: string | null;
  poster_proxy_url: string | null;
  stype: number;
  release_year: string;
  season: number;
  episode: number;
  timestamp: number;
  duration_seconds: number | null;
  progress_seconds: number;
  completed: boolean;
  progress_pct: number | null;
  time_ago: string;
}

export interface HistoryResponse {
  continue_watching: CatalogCard[];
  recent: HistoryItem[];
}

export interface FavoriteItem {
  provider: string;
  subject_id: string;
  title: string;
  cover_url: string | null;
  poster_proxy_url: string | null;
  media_type: "movie" | "series";
  stype: number;
  release_year: string;
  added_at: number;
}

export interface TvChannel {
  id: string;
  name: string;
  logo: string | null;
  group: string;
  tv_relay_key: string;
  playlist: string;
}

export interface TvChannelsResponse {
  playlists: string[];
  groups: string[];
  channels: TvChannel[];
  warnings: string[];
}

export interface InstalledAddon {
  manifest_url: string;
  name: string;
  version: string | null;
  description: string | null;
  enabled: boolean;
  is_core?: boolean;
  provides_catalog: boolean;
  provides_meta: boolean;
  provides_stream: boolean;
  id_prefixes: string[];
  types: string[];
}

export interface DownloadJob {
  id: string;
  title: string;
  provider: string;
  subject_id: string;
  season: number;
  episode: number;
  quality: string;
  status: "queued" | "downloading" | "paused" | "completed" | "failed";
  downloaded_bytes: number;
  total_bytes: number | null;
  bytes_per_second: number;
  progress_pct: number;
  destination_path: string;
  error: string | null;
  created_at: number;
}

export interface ThumbEvent {
  job_id: string;
  status: string;
  ready_sprites: number;
  tile_count?: number | null;
  covered_until?: number | null;
  complete?: boolean | null;
  vtt_url: string | null;
  error: string | null;
}

export interface AppConfig {
  active_mode: string;
  active_provider: string;
  moviebox_enabled: boolean;
  fourkhdhub_enabled: boolean;
  dramachi_enabled: boolean;
  tv_enabled: boolean;
  addons_enabled: boolean;
  default_player: string | null;
  download_dir: string | null;
  vlc_path: string | null;
  mpv_path: string | null;
  iina_path: string | null;
}

export interface ConfigResponse {
  config: AppConfig;
  resolved_download_dir: string;
  active_provider_key: string;
}

export type VerticalAlign = "bottom" | "center" | "top";
export type EdgeStyle = "drop-shadow" | "outline" | "none";

export interface SubtitleStyleSettings {
  fontSizePx: number;
  verticalAlign: VerticalAlign;
  verticalOffsetPct: number;
  bgOpacity: number;
  textColor: string;
  edgeStyle: EdgeStyle;
  syncOffsetSecs: number;
}

export interface UserProfile {
  user_id: string;
  is_guest: boolean;
  display_name: string;
  avatar_url: string | null;
  email: string | null;
  phone_number: string | null;
  linked_providers: string[];
  history_revision: number;
  likes_revision: number;
  lists_revision: number;
  prefs_revision: number;
}

export interface TombstoneEntry {
  key: string;
  deleted_at_ms: number;
}

export interface SyncStatusResponse {
  history_revision: number;
  likes_revision: number;
  lists_revision: number;
  prefs_revision: number;
  server_time_ms: number;
  cloud_sync_enabled: boolean;
}

export interface SyncedHistoryItem {
  provider: string;
  subject_id: string;
  title: string;
  cover_url: string | null;
  stype: number;
  release_year: string;
  season: number;
  episode: number;
  timestamp: number;
  duration_seconds: number | null;
  progress_seconds: number;
  completed: boolean;
  stream_filename: string | null;
  updated_at_ms: number;
  device_id: string | null;
}

export interface SyncedLikeItem {
  provider: string;
  subject_id: string;
  title: string;
  cover_url: string | null;
  stype: number;
  release_year: string;
  added_at: number;
  updated_at_ms: number;
}

export interface WatchlistItem {
  provider: string;
  subject_id: string;
  title: string;
  cover_url: string | null;
  stype: number;
  release_year: string;
  added_at_ms: number;
}

export interface UserWatchlist {
  id: string;
  title: string;
  description: string;
  cover_url: string | null;
  poster_proxy_url?: string | null;
  items: WatchlistItem[];
  deleted_items: Record<string, number>;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface UserPrefs {
  subtitle_styles: {
    font_size_px: number;
    vertical_align: VerticalAlign;
    vertical_offset_pct: number;
    bg_opacity: number;
    text_color: string;
    edge_style: EdgeStyle;
    sync_offset_secs: number;
  };
  video_fit_mode: "auto" | "fit" | "fill";
  preferred_audio_lang: string | null;
  preferred_sub_lang: string | null;
  max_quality_height: number | null;
  active_provider: string | null;
  updated_at_ms: number;
}
