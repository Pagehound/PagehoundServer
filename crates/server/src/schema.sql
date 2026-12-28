PRAGMA journal_mode=WAL;
BEGIN IMMEDIATE;
CREATE TABLE libraries (
    id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, root TEXT NOT NULL UNIQUE
) STRICT;
CREATE TABLE users (
    id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
    download INTEGER NOT NULL, active INTEGER NOT NULL DEFAULT 1,
    role TEXT NOT NULL DEFAULT 'user' CHECK(role IN ('user','admin','root','guest'))
) STRICT;
CREATE TABLE grants (
    user TEXT REFERENCES users, library TEXT REFERENCES libraries, PRIMARY KEY(user,library)
) STRICT;
CREATE TABLE logins (
    id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users,
    access TEXT UNIQUE NOT NULL, refresh TEXT UNIQUE NOT NULL,
    access_until INTEGER NOT NULL, expires INTEGER NOT NULL
) STRICT;
CREATE TABLE items (
    id TEXT PRIMARY KEY, library TEXT NOT NULL REFERENCES libraries,
    digest TEXT NOT NULL, active INTEGER NOT NULL, added INTEGER NOT NULL,
    title TEXT NOT NULL, author TEXT NOT NULL, kind TEXT NOT NULL, tracks TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX live_recordings ON items(library,digest) WHERE active=1;
CREATE INDEX listing ON items(library,active,title,id);
CREATE TABLE places (
    user TEXT REFERENCES users, item TEXT REFERENCES items, seconds REAL NOT NULL,
    revision INTEGER NOT NULL, started INTEGER NOT NULL, updated INTEGER NOT NULL,
    finished INTEGER NOT NULL DEFAULT 0, finished_at INTEGER, hidden INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE playback (
    ticket TEXT PRIMARY KEY, login TEXT NOT NULL REFERENCES logins ON DELETE CASCADE,
    item TEXT NOT NULL REFERENCES items, base INTEGER NOT NULL, expires INTEGER NOT NULL
) STRICT;
CREATE INDEX session_owner ON playback(login,item);
CREATE TABLE events (
    seq INTEGER PRIMARY KEY, user TEXT NOT NULL REFERENCES users, item TEXT NOT NULL REFERENCES items,
    revision INTEGER NOT NULL, seconds REAL NOT NULL, updated INTEGER NOT NULL,
    UNIQUE(user,item,revision)
) STRICT;
CREATE TABLE snapshots(
    login TEXT REFERENCES logins ON DELETE CASCADE, item TEXT REFERENCES items, revision INTEGER NOT NULL,
    PRIMARY KEY(login,item)
) STRICT;
CREATE TABLE playback_updates(
    ticket TEXT NOT NULL, user TEXT REFERENCES users, item TEXT REFERENCES items,
    seconds REAL NOT NULL, client_time INTEGER NOT NULL, received INTEGER NOT NULL, outcome TEXT NOT NULL,
    PRIMARY KEY(ticket,client_time,seconds,outcome)
) STRICT;
-- Stable across login revocation. A listener might still have a queued
-- local session even if it has never submitted a single observation.
CREATE TABLE download_history(
    user TEXT REFERENCES users, item TEXT REFERENCES items, PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE downloads(
    login TEXT REFERENCES logins ON DELETE CASCADE, item TEXT REFERENCES items, base INTEGER NOT NULL,
    first_request INTEGER NOT NULL, last_client_update INTEGER NOT NULL, last_session TEXT NOT NULL,
    generation TEXT NOT NULL, PRIMARY KEY(login,item)
) STRICT;
-- Survives logout, re-download and restore. An old session cannot switch copies.
CREATE TABLE offline_sessions(
    user TEXT REFERENCES users, item TEXT REFERENCES items, session TEXT NOT NULL,
    generation TEXT NOT NULL, started INTEGER NOT NULL, held INTEGER NOT NULL,
    PRIMARY KEY(user,item,session)
) STRICT;
CREATE TABLE offline_updates(
    user TEXT REFERENCES users, item TEXT REFERENCES items, session TEXT NOT NULL,
    started INTEGER NOT NULL, updated INTEGER NOT NULL, seconds REAL NOT NULL, outcome TEXT NOT NULL,
    PRIMARY KEY(user,item,session,updated)
) STRICT;
PRAGMA user_version=4;
COMMIT;
