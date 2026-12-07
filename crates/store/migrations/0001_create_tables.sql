-- Hunk IDs, description hashes and comment IDs, which are 128-bit values, are stored as 16 big-endian bytes.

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

-- The version of each change that the user last reviewed, as the app encodes it, such as the trees that the user saw.
CREATE TABLE reviewed_versions (
    change_id TEXT PRIMARY KEY,
    version BLOB NOT NULL
) STRICT, WITHOUT ROWID;

-- The comments, as the user wrote them, which the app never changes but for the user's edits of the body and the sent
-- flag. A comment is on the range of commits whose change IDs `change_ids` holds as a JSON array, newest first, one for
-- a comment on one commit, and `commit_id` is the commit that the comment was written on: the newest commit of the
-- range, as it was then. A comment on a description names its commit in `description_change_id`. A comment on a
-- directory of the files pane has the target `directory`, with the directory in `path`.
--
-- A comment on text of a description or of a file has an anchor, in the columns from `version` to `lines`, and the
-- level of the review tree that it was written at, in `level`: `entry` for a description as a whole, `hunk`, `line` or
-- `token`. The other comments leave those columns NULL. `version` holds the version of the text that the anchor refers
-- to, as the app identifies it. The anchored text runs from the byte `start_byte` of the line `start_line` up to the
-- byte `end_byte` of the line `end_line`, so whole lines end at the start of the line after them. `lines` holds the
-- lines from the start's line to the line of the text's last character, each followed by a line feed. `sent` says
-- whether the user sent the comment to the agent.
CREATE TABLE comments (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    change_ids TEXT NOT NULL
        CHECK (json_valid(change_ids) AND json_type(change_ids) = 'array' AND json_array_length(change_ids) > 0),
    commit_id TEXT NOT NULL CHECK (length(commit_id) = 40),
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
    body TEXT NOT NULL,
    sent INTEGER NOT NULL DEFAULT 0 CHECK (sent IN (0, 1))
) STRICT;

-- State of the app's interface that outlasts a run, such as the open modes or the history of the search, by a key
-- that the app chooses, in an encoding that the app chooses.
CREATE TABLE ui_state (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL
) STRICT, WITHOUT ROWID;
