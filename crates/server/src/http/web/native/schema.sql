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
-- Like the anchor, a manual finish belongs to exactly one saved position.
-- A fresh observation from any writer supersedes it by advancing revision.
CREATE TABLE IF NOT EXISTS native_manual(
 user TEXT REFERENCES users, item TEXT REFERENCES items, revision INTEGER NOT NULL,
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
CREATE INDEX IF NOT EXISTS native_paragraph ON native_cues(job,spine,para,word);
-- Before private libraries all clients saw the same pair clock. Copy it
-- without firing cleanup or losing pending operations on upgrade.
DROP TRIGGER IF EXISTS native_way_back_cleanup;
DROP TRIGGER IF EXISTS native_pair_cleanup;
DROP TRIGGER IF EXISTS native_pairs_INSERT;
DROP TRIGGER IF EXISTS native_pairs_DELETE;
DROP TRIGGER IF EXISTS native_pairs_UPDATE;
-- This snapshot is for comparing transitions, never for authorizing reads.
-- The old and new endpoints must both enter the reader's delta. Legacy
-- clients have a distinct clock because they never see mixed pairs.
CREATE TABLE IF NOT EXISTS native_pair_state(
 user TEXT, ebook TEXT, audio TEXT, egen TEXT NOT NULL, agen TEXT NOT NULL,
 shared INTEGER NOT NULL, PRIMARY KEY(user,ebook,audio)
) STRICT;
CREATE INDEX IF NOT EXISTS native_pair_text ON native_pair_state(ebook);
CREATE INDEX IF NOT EXISTS native_pair_audio ON native_pair_state(audio);
CREATE VIEW IF NOT EXISTS native_pair_source AS
 SELECT j.user,j.ebook,j.audio,e.digest AS egen,a.digest AS agen,
   NOT EXISTS(SELECT 1 FROM private_libraries WHERE library IN (e.library,a.library)) AS shared
 FROM joined_books j JOIN items e ON e.id=j.ebook JOIN items a ON a.id=j.audio;
INSERT OR IGNORE INTO native_pair_state SELECT * FROM native_pair_source;

-- On the first upgrade a mount may already be missing, or either
-- grant may have been revoked. Seed only existing pairs, never a guess
-- from titles or places. This does not confer access to either endpoint.
WITH prior(user,ebook,audio) AS (
 SELECT user,ebook,audio FROM native_tie
 UNION SELECT user,ebook,audio FROM native_migration
 UNION SELECT w.owner,w.ebook,w.item FROM work w JOIN native_maps m ON m.job=w.id
   WHERE w.kind='align' AND w.state='ready'
 UNION SELECT user,ebook,audio FROM native_follow WHERE ebook<>audio
 UNION SELECT user,item,other FROM native_way_back
 UNION SELECT user,other,item FROM native_way_back
 UNION SELECT user,item,other FROM native_previous
 UNION SELECT user,other,item FROM native_previous
 UNION SELECT g.user,p.ebook,p.audio FROM pairs p
   JOIN items e ON e.id=p.ebook JOIN items a ON a.id=p.audio
   JOIN grants g ON g.library=e.library JOIN grants ga ON ga.library=a.library AND ga.user=g.user
   WHERE e.active=2 OR a.active=2
)
INSERT OR IGNORE INTO native_pair_state
 SELECT h.user,p.ebook,p.audio,e.digest,a.digest,1 FROM prior h JOIN pairs p USING(ebook,audio)
 JOIN items e ON e.id=p.ebook AND e.active IN (1,2) AND e.kind='epub'
 JOIN items a ON a.id=p.audio AND a.active IN (1,2) AND a.kind='audio'
 WHERE NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='native_pair_added')
 AND NOT EXISTS(SELECT 1 FROM private_libraries WHERE library IN (e.library,a.library));

INSERT OR IGNORE INTO native_versions
 SELECT 'pair',g.user,v.item,v.rev,v.seq FROM native_versions v
 JOIN items i ON i.id=v.item JOIN grants g ON g.library=i.library
 WHERE v.kind='pair' AND v.user='';
INSERT OR IGNORE INTO native_versions
 SELECT 'shared_pair',g.user,v.item,v.rev,v.seq FROM native_versions v
 JOIN items i ON i.id=v.item JOIN grants g ON g.library=i.library
 WHERE v.kind='pair' AND v.user='';
-- Readers with a temporarily revoked grant have no grants row to
-- join against. Their own surviving v4 history identifies their pair.
INSERT OR IGNORE INTO native_versions
 SELECT k.kind,s.user,v.item,v.rev,v.seq FROM native_versions v
 JOIN native_pair_state s ON s.ebook=v.item OR s.audio=v.item
 CROSS JOIN (SELECT 'pair' AS kind UNION ALL SELECT 'shared_pair') k
 WHERE v.kind='pair' AND v.user='';
DELETE FROM native_versions WHERE kind='pair' AND user='';

CREATE VIEW IF NOT EXISTS native_pair_tick AS
 SELECT NULL AS user,NULL AS ebook,NULL AS audio,NULL AS personal,NULL AS shared WHERE 0;
DROP TRIGGER IF EXISTS native_tick_pair;
CREATE TRIGGER native_tick_pair INSTEAD OF INSERT ON native_pair_tick BEGIN
 UPDATE native_identity SET seq=seq+1;
 INSERT INTO native_versions(kind,user,item,rev,seq)
 SELECT scope,NEW.user,endpoint,1,seq FROM native_identity
 CROSS JOIN (SELECT 'pair' AS scope WHERE NEW.personal UNION ALL SELECT 'shared_pair' WHERE NEW.shared
   UNION ALL SELECT 'pair_visibility' WHERE NOT NEW.personal AND NOT NEW.shared)
 CROSS JOIN (SELECT NEW.ebook AS endpoint UNION ALL SELECT NEW.audio)
 WHERE 1 ON CONFLICT(kind,user,item) DO UPDATE SET seq=excluded.seq,rev=rev+1;
END;
CREATE TABLE IF NOT EXISTS pending_timings(
 user TEXT,ebook TEXT,audio TEXT,PRIMARY KEY(user,ebook,audio)
) STRICT;
DROP TRIGGER IF EXISTS native_pair_added;
CREATE TRIGGER native_pair_added AFTER INSERT ON native_pair_state BEGIN
 -- A replacement ends the suspension of a displaced match permanently.
 DELETE FROM native_pair_state WHERE user=NEW.user AND ebook=NEW.ebook AND audio<>NEW.audio;
 DELETE FROM native_pair_state WHERE user=NEW.user AND audio=NEW.audio AND ebook<>NEW.ebook;
 INSERT OR IGNORE INTO pending_timings VALUES(NEW.user,NEW.ebook,NEW.audio);
 INSERT INTO native_pair_tick VALUES(NEW.user,NEW.ebook,NEW.audio,1,NEW.shared);
END;
CREATE TRIGGER IF NOT EXISTS native_pair_audience AFTER UPDATE OF shared ON native_pair_state
 WHEN OLD.shared<>NEW.shared BEGIN
 INSERT INTO native_pair_tick VALUES(NEW.user,NEW.ebook,NEW.audio,0,1);
END;
CREATE TRIGGER IF NOT EXISTS native_pair_removed AFTER DELETE ON native_pair_state BEGIN
 DELETE FROM pending_timings WHERE user=OLD.user AND ebook=OLD.ebook AND audio=OLD.audio;
 INSERT INTO native_pair_tick VALUES(OLD.user,OLD.ebook,OLD.audio,1,OLD.shared);
 DELETE FROM native_tie WHERE user=OLD.user AND ebook=OLD.ebook AND audio=OLD.audio;
 DELETE FROM native_migration WHERE user=OLD.user AND ebook=OLD.ebook AND audio=OLD.audio;
 DELETE FROM native_follow WHERE user=OLD.user AND ebook=OLD.ebook AND audio=OLD.audio;
 DELETE FROM native_previous WHERE user=OLD.user AND item IN (OLD.ebook,OLD.audio) AND other IN (OLD.ebook,OLD.audio);
 DELETE FROM native_way_back WHERE user=OLD.user AND item IN (OLD.ebook,OLD.audio) AND other IN (OLD.ebook,OLD.audio);
END;

-- Check both sides of displaced matches. Shared baseline changes affect
-- just that edge. Grant changes may also expose the old shared baseline.
CREATE VIEW IF NOT EXISTS native_pair_edges AS
 SELECT user,ebook,audio FROM native_pair_state
 UNION ALL SELECT user,ebook,audio FROM joined_books;
CREATE VIEW IF NOT EXISTS native_recheck AS SELECT NULL AS user,NULL AS ebook,NULL AS audio WHERE 0;
-- A missing mount or loss of a grant suspends access. Keep the
-- original clocks only while both generations and
-- the actual underlying choice still exist. All reads use joined_books.
DROP TRIGGER IF EXISTS native_recheck_pair;
CREATE TRIGGER native_recheck_pair INSTEAD OF INSERT ON native_recheck BEGIN
 DELETE FROM native_pair_state WHERE user=NEW.user AND ebook=NEW.ebook AND audio=NEW.audio
 AND NOT EXISTS(
   SELECT 1 FROM items e,items a
   WHERE e.id=NEW.ebook AND e.kind='epub' AND e.active IN (1,2) AND e.digest=native_pair_state.egen
   AND a.id=NEW.audio AND a.kind='audio' AND a.active IN (1,2) AND a.digest=native_pair_state.agen
   AND NOT EXISTS(SELECT 1 FROM private_libraries WHERE library IN (e.library,a.library) AND owner<>NEW.user)
   AND (EXISTS(SELECT 1 FROM user_pairs WHERE user=NEW.user AND ebook=NEW.ebook AND audio=NEW.audio)
        OR (EXISTS(SELECT 1 FROM pairs WHERE ebook=NEW.ebook AND audio=NEW.audio)
           AND NOT EXISTS(SELECT 1 FROM user_separated WHERE user=NEW.user AND ebook=NEW.ebook AND audio=NEW.audio)))
   AND NOT EXISTS(SELECT 1 FROM joined_books j WHERE j.user=NEW.user AND
     ((j.ebook=NEW.ebook AND j.audio<>NEW.audio) OR (j.audio=NEW.audio AND j.ebook<>NEW.ebook))));
 INSERT INTO native_pair_state SELECT * FROM native_pair_source
 WHERE user=NEW.user AND ebook=NEW.ebook AND audio=NEW.audio
 ON CONFLICT(user,ebook,audio) DO UPDATE SET shared=excluded.shared WHERE shared<>excluded.shared;
END;
CREATE TRIGGER IF NOT EXISTS native_baseline_added AFTER INSERT ON pairs BEGIN
 INSERT INTO native_recheck SELECT user,ebook,audio FROM joined_books WHERE ebook=NEW.ebook AND audio=NEW.audio;
END;
CREATE TRIGGER IF NOT EXISTS native_baseline_removed AFTER DELETE ON pairs BEGIN
 INSERT INTO native_recheck SELECT user,ebook,audio FROM native_pair_state WHERE ebook=OLD.ebook AND audio=OLD.audio;
END;
CREATE TRIGGER IF NOT EXISTS native_baseline_changed AFTER UPDATE OF ebook,audio ON pairs BEGIN
 INSERT INTO native_recheck SELECT user,ebook,audio FROM native_pair_state WHERE ebook=OLD.ebook AND audio=OLD.audio;
 INSERT INTO native_recheck SELECT user,ebook,audio FROM joined_books WHERE ebook=NEW.ebook AND audio=NEW.audio;
END;
CREATE TRIGGER IF NOT EXISTS native_preference_changed AFTER UPDATE OF ebook,audio ON user_pairs BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges
 WHERE user=NEW.user AND (ebook IN (OLD.ebook,NEW.ebook) OR audio IN (OLD.audio,NEW.audio));
END;
CREATE TRIGGER IF NOT EXISTS native_preference_added AFTER INSERT ON user_pairs BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user=NEW.user AND (ebook=NEW.ebook OR audio=NEW.audio);
END;
CREATE TRIGGER IF NOT EXISTS native_preference_removed AFTER DELETE ON user_pairs BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user=OLD.user AND (ebook=OLD.ebook OR audio=OLD.audio);
END;
CREATE TRIGGER IF NOT EXISTS native_separation_added AFTER INSERT ON user_separated BEGIN
 INSERT INTO native_recheck VALUES(NEW.user,NEW.ebook,NEW.audio);
END;
CREATE TRIGGER IF NOT EXISTS native_separation_removed AFTER DELETE ON user_separated BEGIN
 INSERT INTO native_recheck VALUES(OLD.user,OLD.ebook,OLD.audio);
END;
DROP TRIGGER IF EXISTS native_pair_granted;
CREATE TRIGGER native_pair_granted AFTER INSERT ON grants BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user=NEW.user;
 INSERT OR IGNORE INTO pending_timings SELECT j.* FROM joined_books j
 WHERE j.user=NEW.user AND EXISTS(SELECT 1 FROM items i WHERE i.library=NEW.library AND i.id IN (j.ebook,j.audio));
END;
-- Preserve saved state and cancel this reader's worker claim immediately.
-- Regranting access can't revive the claim. Other readers remain eligible.
CREATE VIEW IF NOT EXISTS native_access_lost AS SELECT NULL AS user WHERE 0;
CREATE TRIGGER IF NOT EXISTS native_cancel_demands INSTEAD OF INSERT ON native_access_lost BEGIN
 UPDATE work SET state='canceled',claim='',updated=cast(unixepoch('subsec')*1000 AS INTEGER)
 WHERE owner=NEW.user AND kind='align' AND state IN ('queued','running','paused','requested','stopping')
 AND NOT EXISTS(SELECT 1 FROM joined_books j WHERE j.user=NEW.user AND j.ebook=work.ebook AND j.audio=work.item);
END;
DROP TRIGGER IF EXISTS native_pair_revoked;
CREATE TRIGGER native_pair_revoked AFTER DELETE ON grants BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user=OLD.user;
 INSERT INTO native_access_lost VALUES(OLD.user);
END;
DROP TRIGGER IF EXISTS native_pair_regranted;
CREATE TRIGGER native_pair_regranted AFTER UPDATE OF user,library ON grants BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user IN (OLD.user,NEW.user);
 INSERT INTO native_access_lost VALUES(OLD.user);
 INSERT OR IGNORE INTO pending_timings SELECT j.* FROM joined_books j
 WHERE j.user=NEW.user AND EXISTS(SELECT 1 FROM items i WHERE i.library=NEW.library AND i.id IN (j.ebook,j.audio));
END;
-- A disabled account can miss baseline inserts and pair changes while
-- it has no active projection. Re-evaluate only that reader on return.
CREATE TRIGGER IF NOT EXISTS native_pair_disabled AFTER UPDATE OF active ON users
 WHEN OLD.active=1 AND NEW.active=0 BEGIN
 INSERT INTO native_access_lost VALUES(NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS native_pair_reactivated AFTER UPDATE OF active ON users
 WHEN OLD.active=0 AND NEW.active=1 BEGIN
 INSERT INTO native_recheck SELECT DISTINCT * FROM native_pair_edges WHERE user=NEW.id;
 INSERT OR IGNORE INTO pending_timings SELECT * FROM joined_books WHERE user=NEW.id;
END;
DROP TRIGGER IF EXISTS native_pair_access;
CREATE TRIGGER native_pair_access AFTER UPDATE OF active,library,digest,kind ON items
 -- Before activation, preserve the v4 clock across a transient missing
 -- mount. Reconciliation deletes the actual pair on permanent retirement.
 WHEN (OLD.active<>NEW.active AND (NEW.active=1 OR (SELECT enabled FROM library_policy)<>0))
 OR OLD.library<>NEW.library OR OLD.digest<>NEW.digest OR OLD.kind<>NEW.kind BEGIN
 INSERT INTO native_recheck
 SELECT * FROM native_pair_edges WHERE ebook=OLD.id
 UNION SELECT * FROM native_pair_edges WHERE audio=OLD.id
 UNION SELECT p.user,p.ebook,p.audio FROM user_pairs u JOIN native_pair_edges p
   ON p.user=u.user AND (p.ebook=u.ebook OR p.audio=u.audio)
   WHERE u.ebook=OLD.id OR u.audio=OLD.id;
 -- A missing edition drops out of joined_books, so a delta based on the
 -- new projection alone would leave its visible companion stale.
 INSERT INTO native_pair_tick SELECT s.user,s.ebook,s.audio,0,0 FROM native_pair_state s
 WHERE OLD.active<>NEW.active AND NEW.id IN (s.ebook,s.audio)
 AND EXISTS(SELECT 1 FROM library_access g WHERE g.user=s.user AND g.library=NEW.library);
 INSERT OR IGNORE INTO pending_timings SELECT * FROM joined_books
 WHERE OLD.active=2 AND NEW.active=1 AND NEW.id IN (ebook,audio);
END;
CREATE TABLE IF NOT EXISTS native_text(
 item TEXT PRIMARY KEY REFERENCES items ON DELETE CASCADE, generation TEXT NOT NULL,
 reading_order TEXT NOT NULL, profile TEXT, description TEXT NOT NULL
) STRICT;
-- One loudness byte per half second of a recording. A null means the last
-- attempt failed. Only a finished waveform is visible to readers.
CREATE TABLE IF NOT EXISTS native_waveforms(
 item TEXT PRIMARY KEY REFERENCES items ON DELETE CASCADE, generation TEXT NOT NULL,
 tried INTEGER NOT NULL, levels BLOB
) STRICT;
-- What the background pass is doing now, and its last measured speed in
-- seconds of audio per second. Readers see it in Activity.
CREATE TABLE IF NOT EXISTS waveform_pass(
 slot INTEGER PRIMARY KEY CHECK(slot=1), item TEXT, started INTEGER NOT NULL, speed REAL NOT NULL
) STRICT;
INSERT OR IGNORE INTO waveform_pass VALUES(1,NULL,0,0);
CREATE INDEX IF NOT EXISTS native_waveform_copies ON native_waveforms(generation);
-- Recent listening decides which recording is measured next.
CREATE INDEX IF NOT EXISTS place_activity ON places(item,updated);
