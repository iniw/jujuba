-- Hunk IDs, description hashes and comment IDs, which are 128-bit values, are stored as 16 big-endian bytes.
-- Rows are never pruned when commits leave the stack or are abandoned, because jj operations can restore them.

-- The versions of descriptions that the user reviewed.
CREATE TABLE description_marks (
    change_id TEXT NOT NULL,
    hash BLOB NOT NULL CHECK (length(hash) = 16),
    PRIMARY KEY (change_id, hash)
) STRICT, WITHOUT ROWID;

-- The hunks that the user reviewed.
CREATE TABLE hunk_marks (
    change_id TEXT NOT NULL,
    path TEXT NOT NULL,
    hunk BLOB NOT NULL CHECK (length(hunk) = 16),
    PRIMARY KEY (change_id, path, hunk)
) STRICT, WITHOUT ROWID;

-- The hunks of combined diffs that the user reviewed.
-- The change IDs are stored as a canonical sorted JSON array of one or more distinct change IDs.
CREATE TABLE combined_hunk_marks (
    change_ids TEXT NOT NULL
        CHECK (json_valid(change_ids) AND json_type(change_ids) = 'array' AND json_array_length(change_ids) > 0),
    path TEXT NOT NULL,
    hunk BLOB NOT NULL CHECK (length(hunk) = 16),
    PRIMARY KEY (change_ids, path, hunk)
) STRICT, WITHOUT ROWID;

-- The version of each change that the user last reviewed, as the app encodes it, such as the trees that the user saw.
CREATE TABLE reviewed_versions (
    change_id TEXT PRIMARY KEY,
    version BLOB NOT NULL
) STRICT, WITHOUT ROWID;

-- The range of commits that the user commented on. The change IDs are ordered newest first.
-- The commit ID names the version of the newest commit when the user wrote the comment.
-- The yanked flag records whether the user copied the current body to the clipboard.
CREATE TABLE comments (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    change_ids TEXT NOT NULL
        CHECK (json_valid(change_ids) AND json_type(change_ids) = 'array' AND json_array_length(change_ids) > 0),
    commit_id TEXT NOT NULL CHECK (length(commit_id) = 40),
    body TEXT NOT NULL,
    yanked INTEGER NOT NULL DEFAULT 0 CHECK (yanked IN (0, 1))
) STRICT;

-- Each target's position records its order in the selection. A text target stores the version and range
-- of its original anchor. Byte offsets are within each line, and the end position is exclusive.
-- The lines column stores the full lines touched by the range, each ending in a line feed.
CREATE TABLE comment_targets (
    comment_id BLOB NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    target TEXT NOT NULL
        CHECK (target IN ('commits', 'description', 'directory', 'file', 'text')),
    description_change_id TEXT CHECK ((description_change_id IS NOT NULL) = (target = 'description')),
    path TEXT CHECK ((path IS NOT NULL) = (target IN ('directory', 'file', 'text'))),
    side TEXT CHECK (side IN ('old', 'new')) CHECK ((side IS NOT NULL) = (target = 'text')),
    version BLOB CHECK ((version IS NOT NULL) = (target IN ('description', 'text'))),
    start_line INTEGER
        CHECK (start_line BETWEEN 1 AND 4294967295)
        CHECK ((start_line IS NOT NULL) = (version IS NOT NULL)),
    start_byte INTEGER CHECK (start_byte >= 0) CHECK ((start_byte IS NOT NULL) = (version IS NOT NULL)),
    end_line INTEGER
        CHECK (end_line BETWEEN start_line AND 4294967295)
        CHECK ((end_line IS NOT NULL) = (version IS NOT NULL)),
    end_byte INTEGER
        CHECK (end_byte >= 0)
        CHECK (end_line > start_line OR end_byte > start_byte)
        CHECK ((end_byte IS NOT NULL) = (version IS NOT NULL)),
    lines TEXT CHECK ((lines IS NOT NULL) = (version IS NOT NULL)),
    level TEXT
        CHECK (level IN ('entry', 'hunk', 'line', 'token'))
        CHECK ((level IS NOT NULL) = (version IS NOT NULL))
        CHECK (level IS NOT 'entry' OR target = 'description'),
    PRIMARY KEY (comment_id, position)
) STRICT, WITHOUT ROWID;
