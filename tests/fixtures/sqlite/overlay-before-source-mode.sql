-- Verbatim Go overlay migrations from commit 083e55ed67e661931e84d470abffa2461a9bcc15
-- Source: internal/overlay/store.go. This is a schema migration fixture, not a release compatibility promise.
CREATE TABLE IF NOT EXISTS overlay_entries (
	  path TEXT PRIMARY KEY,
	  kind TEXT NOT NULL,
	  backing_path TEXT,
	  mode INTEGER NOT NULL,
	  size_bytes INTEGER NOT NULL DEFAULT 0,
	  mtime_unix_ns INTEGER NOT NULL,
	  ctime_unix_ns INTEGER NOT NULL,
	  source_oid TEXT,
	  target_path TEXT
	);
CREATE INDEX IF NOT EXISTS idx_overlay_kind ON overlay_entries(kind);

