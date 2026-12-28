CREATE TABLE IF NOT EXISTS native_identity(
 slot INTEGER PRIMARY KEY CHECK(slot=1), instance TEXT NOT NULL, generation INTEGER NOT NULL, seq INTEGER NOT NULL
) STRICT;
-- One high-water mark per resource, including resources that have been deleted.
CREATE TABLE IF NOT EXISTS native_versions(
 kind TEXT, user TEXT, item TEXT, rev INTEGER NOT NULL, seq INTEGER NOT NULL,
 PRIMARY KEY(kind,user,item)
) STRICT;
CREATE INDEX IF NOT EXISTS native_recent ON native_versions(user,seq);
CREATE TABLE IF NOT EXISTS native_receipts(
 user TEXT REFERENCES users, operation TEXT, digest TEXT NOT NULL, response TEXT NOT NULL,
 PRIMARY KEY(user,operation)
) STRICT;
CREATE TABLE IF NOT EXISTS native_anchor(
 user TEXT REFERENCES users, item TEXT REFERENCES items, revision INTEGER NOT NULL, anchor TEXT NOT NULL,
 PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE IF NOT EXISTS native_mark(
 id TEXT PRIMARY KEY REFERENCES marks ON DELETE CASCADE, anchor TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS native_follow(
 user TEXT REFERENCES users, ebook TEXT REFERENCES items, audio TEXT REFERENCES items, mode TEXT NOT NULL,
 PRIMARY KEY(user,ebook,audio)
) STRICT;
CREATE TABLE IF NOT EXISTS native_tie(
 user TEXT REFERENCES users, ebook TEXT REFERENCES items, audio TEXT REFERENCES items,
 reading INTEGER NOT NULL, listening INTEGER NOT NULL, map TEXT NOT NULL, pair INTEGER NOT NULL,
 positions TEXT, PRIMARY KEY(user,ebook,audio)
) STRICT;
CREATE TABLE IF NOT EXISTS native_finish(
 user TEXT PRIMARY KEY REFERENCES users, mark INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS native_maps(
 job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, ebook_generation TEXT NOT NULL,
 audio_generation TEXT NOT NULL, spine TEXT NOT NULL, pair INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS native_cues(
 job TEXT REFERENCES native_maps ON DELETE CASCADE, ms INTEGER, word INTEGER NOT NULL, spine INTEGER NOT NULL, para INTEGER NOT NULL,
 PRIMARY KEY(job,ms), UNIQUE(job,word)
) STRICT;
CREATE TABLE IF NOT EXISTS native_held(
 id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users, item TEXT NOT NULL REFERENCES items, seconds REAL NOT NULL,
 updated INTEGER NOT NULL, revision INTEGER NOT NULL, source TEXT NOT NULL, client_time INTEGER NOT NULL, UNIQUE(user,item,source)
) STRICT;
CREATE TABLE IF NOT EXISTS native_preview(
 login TEXT PRIMARY KEY REFERENCES logins ON DELETE CASCADE, token TEXT UNIQUE NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS native_migration(
 user TEXT REFERENCES users, ebook TEXT REFERENCES items, audio TEXT REFERENCES items,
 first TEXT NOT NULL, revision INTEGER NOT NULL, pair INTEGER NOT NULL, hold_id TEXT NOT NULL, PRIMARY KEY(user,ebook,audio)
) STRICT;
CREATE TABLE IF NOT EXISTS native_resolved(
 user TEXT REFERENCES users, item TEXT REFERENCES items, source TEXT,
 PRIMARY KEY(user,item,source)
) STRICT;
CREATE TABLE IF NOT EXISTS native_previous(
 user TEXT REFERENCES users, item TEXT REFERENCES items, revision INTEGER NOT NULL,
 other TEXT NOT NULL, other_revision INTEGER NOT NULL, before TEXT NOT NULL,
 PRIMARY KEY(user,item)
) STRICT;
-- A mark's single-step undo and a position displaced by repeated follows
-- have different lifetimes. Keep the latter on the edition that gave way.
CREATE TABLE IF NOT EXISTS native_way_back(
 user TEXT REFERENCES users, item TEXT REFERENCES items, other TEXT REFERENCES items,
 generation TEXT NOT NULL, other_generation TEXT NOT NULL, pair INTEGER NOT NULL,
 revision INTEGER NOT NULL, before TEXT NOT NULL, companion TEXT, map TEXT,
 PRIMARY KEY(user,item)
) STRICT;
CREATE TRIGGER IF NOT EXISTS native_way_back_cleanup AFTER DELETE ON pairs BEGIN
 DELETE FROM native_way_back WHERE item IN (old.ebook,old.audio) OR other IN (old.ebook,old.audio);
END;
CREATE INDEX IF NOT EXISTS native_paragraph ON native_cues(job,spine,para,word);
CREATE TRIGGER IF NOT EXISTS native_pair_cleanup AFTER DELETE ON pairs BEGIN
 DELETE FROM native_tie WHERE ebook=old.ebook AND audio=old.audio;
 DELETE FROM native_migration WHERE ebook=old.ebook AND audio=old.audio;
 DELETE FROM native_follow WHERE ebook=old.ebook AND audio=old.audio;
 DELETE FROM native_previous WHERE item IN (old.ebook,old.audio) OR other IN (old.ebook,old.audio);
END;
CREATE TABLE IF NOT EXISTS native_text(
 item TEXT PRIMARY KEY REFERENCES items ON DELETE CASCADE, generation TEXT NOT NULL,
 reading_order TEXT NOT NULL, profile TEXT, description TEXT NOT NULL
) STRICT;
