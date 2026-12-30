use super::*;

fn fixture() -> (Connection, User) {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
        .unwrap();
    c.execute_batch(include_str!("../../../../../schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../../../catalog.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../../schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../../../../storage/uploads/schema.sql"))
        .unwrap();
    crate::http::web::native::init(&mut c).unwrap();
    c.execute_batch(
        r#"INSERT INTO users VALUES('a','Admin','unused',1,1,'admin'),
            ('b','Ben','unused',0,1,'user'),('c','Cass','unused',0,1,'user'),
            ('r','Root','unused',1,1,'root');
        INSERT INTO logins VALUES('web','a','admin','refresh',9999999999999,9999999999999);
        INSERT INTO libraries VALUES('src','Books','/books'),('dst','Stories','uploads:dst'),
            ('third','Third','/third');
        INSERT INTO grants VALUES('a','src'),('b','src'),('a','dst'),('c','dst'),('a','third');
        INSERT INTO items VALUES
            ('sound','src','sound-recording',1,1,'Sound','A','audio','[]'),
            ('text','src','copy:epub-file',1,2,'Text','A','epub','[{"rel":"copy.epub","digest":"epub-file"}]'),
            ('missing','src','lost-recording',2,3,'Missing','A','audio','[{"digest":"lost-file"}]'),
            ('gone','src','inactive',0,4,'Gone','A','audio','[]'),
            ('other','dst','another',1,5,'Other','B','epub','[]');
        INSERT INTO reading_copies VALUES('text','/state/editions','src','original.mobi');
        INSERT INTO ebook_preview VALUES('draft','a','src','draft.mobi','Draft','A','/state/editions',
            '[{"rel":"draft.epub"}]',9999999999999);
        INSERT INTO pairs VALUES('text','sound',1);
        INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('b','sound',45.5,4,1,2);
        INSERT INTO reading VALUES('a','text',2,5,3,1,0);
        INSERT INTO collections VALUES('mine','a','Keep');
        INSERT INTO membership VALUES('mine','text',1);
        INSERT INTO shelves VALUES('old','src','Old','',0),('new','dst','New','',0);
        INSERT INTO shelf_books VALUES('old','text',1),('new','other',1);
        INSERT INTO edition_aliases VALUES('text','legacy','old-id');
        INSERT INTO playback VALUES('play','web','sound',0,1);
        INSERT INTO snapshots VALUES('web','text',1);
        INSERT INTO downloads VALUES('web','sound',1,1,1,'session','generation');
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated,claim) VALUES
            ('encode','a','sound',NULL,'mp3','ready',0,0,1,''),
            ('read','b','sound','text','align','running',0,0,1,'old-claim');
        UPDATE library_policy SET enabled=1;"#,
    ).unwrap();
    let u = authenticate(&c, "admin").unwrap();
    (c, u)
}

fn confirm(c: &Connection, u: &User, src: &str, dst: Option<&str>, delete: bool) -> Api<()> {
    let tx = rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    remove(&tx, u, src, dst, delete)?;
    tx.commit()?;
    Ok(())
}

fn exists(c: &Connection, sql: &str) -> bool {
    c.prepare(sql).unwrap().exists([]).unwrap()
}

#[test]
fn transfer_keeps_identity_first_mount_and_only_the_destination_audience() {
    let (c, u) = fixture();
    c.execute_batch(r#"INSERT INTO items VALUES('upload','src','copy:upload:extra',2,6,'Extra','A','audio','[]');
        INSERT INTO uploaded_books VALUES('upload','/state/uploads/.book-extra');
        UPDATE managed_editions SET contributor='b',bytes=123 WHERE item='upload';
        INSERT INTO managed_pending VALUES('upload');
        INSERT INTO metadata(item,data,original,revision,updated,source) VALUES
        ('other','{"series":[{"name":"Books","id":"dst-series"}]}','{}',2,1,'File'),
        ('text','{"series":[{"name":"Books","id":"old","sequence":"7"},{"name":"New","id":"before"}]}',
         '{"series":[{"name":"New","id":"before"}]}',1,1,'File');"#).unwrap();
    let prior = pair_rev(&c, "a", "text").unwrap();
    confirm(&c, &u, "src", Some("dst"), false).unwrap();
    assert!(exists(
        &c,
        "SELECT 1 FROM libraries WHERE id='src' AND name='@pagehound/retired/src' AND root='retired:src'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM grants WHERE library='src' OR (library='dst' AND user NOT IN ('a','c'))"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM items WHERE id='missing' AND active=2 AND library='dst'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM items WHERE id='gone' AND active=0 AND library='src'"
    ));
    assert_eq!(book(&c, "c", "sound").unwrap().root, "/books");
    assert!(book(&c, "b", "sound").is_err());
    assert!(exists(
        &c,
        "SELECT 1 FROM managed_editions WHERE item='sound' AND revision=2 AND contributor IS NULL"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM uploaded_books JOIN managed_editions USING(item)
        JOIN managed_pending USING(item) JOIN items ON id=item WHERE item='upload' AND library='dst'
        AND root='/state/uploads/.book-extra' AND active=2 AND contributor='b' AND bytes=123
        AND revision=2 AND retired IS NULL AND item NOT IN (SELECT item FROM pinned_media)"
    ));
    assert_eq!(pair_rev(&c, "a", "text").unwrap(), prior);
    assert!(exists(
        &c,
        "SELECT 1 FROM joined_books WHERE user='c' AND ebook='text' AND audio='sound'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM reading JOIN membership USING(item) WHERE item='text' AND paragraph=5 AND collection='mine'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM places WHERE item='sound' AND user='b' AND seconds=45.5 AND revision=4"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM shelf_books WHERE shelf='new' AND item='other'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM shelves WHERE library='src' UNION ALL SELECT 1 FROM edition_aliases"
    ));
    assert!(exists(&c,"SELECT 1 FROM metadata WHERE item='text' AND data->>'$.series[0].id'='dst-series'
        AND data->>'$.series[0].sequence'='7' AND data->>'$.series[1].id'=original->>'$.series[0].id'
        AND original->>'$.series[0].id'<>'before'"));
    assert!(!exists(
        &c,
        "SELECT 1 FROM downloads UNION ALL SELECT 1 FROM playback UNION ALL SELECT 1 FROM snapshots"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM work WHERE id='read' AND state='canceled' AND claim=''"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM work WHERE id='encode' AND state='expired'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM reading_copies WHERE item='text' AND library='dst' AND root='/state/editions'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM ebook_preview UNION ALL SELECT 1 FROM edition_trash WHERE name='copy.epub'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM edition_trash WHERE name='draft.epub'"
    ));
    confirm(&c, &u, "dst", Some("third"), false).unwrap();
    assert_eq!(book(&c, "a", "sound").unwrap().root, "/books");
    assert!(exists(
        &c,
        "SELECT 1 FROM pinned_media WHERE item='missing' AND root='/books'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM pinned_media WHERE item='text' UNION ALL SELECT 1 FROM retired_roots WHERE library='dst'"
    ));
    assert!(!exists(&c, "PRAGMA foreign_key_check"));
}

#[test]
fn conflicts_cover_missing_uploads_mounts_and_conversion_paths() {
    let (c, u) = fixture();
    c.execute_batch(
        r#"INSERT INTO items VALUES
        ('one','dst','copy:upload:sound-recording',2,1,'One','','audio','[]'),
        ('two','dst','copy:lost-file',1,2,'Two','','epub','[]'),
        ('three','dst','third-recording',1,3,'Three','','epub','[{"digest":"epub-file"}]');"#,
    )
    .unwrap();
    assert_eq!(
        conflicts(&c, "src", "dst").unwrap(),
        ["Missing", "Sound", "Text"]
    );
    assert_eq!(
        confirm(&c, &u, "src", Some("dst"), false).unwrap_err().0,
        Code::CONFLICT
    );
    c.execute_batch(
        "UPDATE items SET active=0 WHERE id IN ('one','two','three');
        INSERT INTO reading_copies VALUES('other','/state/editions','dst','original.mobi');",
    )
    .unwrap();
    assert_eq!(conflicts(&c, "src", "dst").unwrap(), ["Text"]);
    assert_eq!(
        confirm(&c, &u, "src", Some("dst"), false).unwrap_err().0,
        Code::CONFLICT
    );
    assert!(exists(
        &c,
        "SELECT 1 FROM grants WHERE library='src' AND user='b'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM pinned_media UNION ALL SELECT 1 FROM edition_trash"
    ));
}

#[test]
fn deletion_detaches_accepted_and_preview_files_only_on_commit() {
    let (c, u) = fixture();
    c.execute_batch(
        r#"INSERT INTO items VALUES('upload','src','copy:upload:media',2,1,'Upload','','audio',
        '[{"rel":"sound.mp3","mime":"audio/mpeg","bytes":100,"secs":1,"title":"Sound","disc":0,
           "digest":"media","stamp":"fixture","album":"","author":""}]');
        INSERT INTO uploaded_books VALUES('upload','/state/uploads/.book-test');
        INSERT INTO managed_pending VALUES('upload');
        CREATE TRIGGER fail_retire BEFORE UPDATE OF root ON libraries
            BEGIN SELECT RAISE(ABORT,'fail after queuing cleanup'); END;"#,
    )
    .unwrap();
    assert!(confirm(&c, &u, "src", None, false).is_err());
    assert!(exists(
        &c,
        "SELECT 1 FROM uploaded_books JOIN items ON id=item WHERE active=2"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM managed_trash UNION ALL SELECT 1 FROM edition_trash"
    ));
    assert!(exists(&c, "SELECT 1 FROM ebook_preview"));
    c.execute_batch("DROP TRIGGER fail_retire").unwrap();
    confirm(&c, &u, "src", None, false).unwrap();
    assert!(!exists(
        &c,
        "SELECT 1 FROM items WHERE library='src' AND active<>0 UNION ALL SELECT 1 FROM original_deletions"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM managed_trash WHERE item='upload' AND leaf='.book-test'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM managed_editions WHERE item='upload' AND retired IS NOT NULL"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM uploaded_books UNION ALL SELECT 1 FROM managed_pending UNION ALL SELECT 1 FROM reading_copies"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM edition_trash WHERE name='copy.epub'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM edition_trash WHERE name='draft.epub'"
    ));
    assert!(!exists(
        &c,
        "SELECT 1 FROM pairs UNION ALL SELECT 1 FROM grants WHERE library='src'"
    ));
    assert!(exists(
        &c,
        "SELECT 1 FROM places WHERE user='b' AND item='sound' AND seconds=45.5"
    ));
    assert!(!exists(&c, "PRAGMA foreign_key_check"));
}

#[test]
fn opt_in_queues_only_the_moved_original_and_a_rollback_leaves_it_intact() {
    let (mut c, u) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sound.mp3");
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    std::fs::write(&file, frame.repeat(180)).unwrap();
    let tracks =
        [
            crate::catalog::inspect(dir.path(), "sound.mp3".into(), "mp3", &Default::default())
                .unwrap(),
        ];
    c.execute(
        "UPDATE libraries SET root=? WHERE id='src'",
        [dir.path().to_string_lossy()],
    )
    .unwrap();
    c.execute(
        "UPDATE items SET tracks=?,digest=? WHERE id='sound'",
        params![
            json!(tracks).to_string(),
            crate::catalog::recording(&tracks)
        ],
    )
    .unwrap();
    c.execute_batch(
        "UPDATE items SET active=0 WHERE id IN ('missing','other');
        UPDATE items SET tracks=json_set(tracks,'$[0].stamp','copy') WHERE id='text';",
    )
    .unwrap();
    confirm(&c, &u, "src", Some("dst"), false).unwrap();
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    remove(&tx, &u, "dst", None, true).unwrap();
    assert!(exists(
        &tx,
        "SELECT 1 FROM original_deletions WHERE item='sound'"
    ));
    tx.rollback().unwrap();
    assert!(!exists(&c, "SELECT 1 FROM original_deletions"));
    assert!(file.exists());
    confirm(&c, &u, "dst", None, true).unwrap();
    assert!(file.exists());
    assert!(!exists(
        &c,
        "SELECT 1 FROM original_deletions WHERE item<>'sound'"
    ));
    crate::storage::originals::drain(&mut c).unwrap();
    assert!(!file.exists());
    assert!(!exists(&c, "SELECT 1 FROM original_deletions"));
}

#[test]
fn rejects_private_ungranted_or_protected_libraries_and_stale_admin() {
    let (c, u) = fixture();
    let private = libraries::own(&c, "a").unwrap();
    assert!(remove(&c, &u, "src", None, false).is_err());
    assert_eq!(
        confirm(&c, &u, "src", Some("src"), false).unwrap_err().0,
        Code::BAD_REQUEST
    );
    assert_eq!(
        confirm(&c, &u, "src", Some("dst"), true).unwrap_err().0,
        Code::BAD_REQUEST
    );
    assert_eq!(
        confirm(&c, &u, "src", Some(&private), false).unwrap_err().0,
        Code::FORBIDDEN
    );
    assert_eq!(
        confirm(&c, &u, &private, None, false).unwrap_err().0,
        Code::FORBIDDEN
    );
    c.execute_batch("DELETE FROM grants WHERE user='a' AND library IN ('dst','third')")
        .unwrap();
    assert_eq!(
        confirm(&c, &u, "src", Some("dst"), false).unwrap_err().0,
        Code::FORBIDDEN
    );
    assert_eq!(
        confirm(&c, &u, "dst", None, false).unwrap_err().0,
        Code::FORBIDDEN
    );
    confirm(&c, &u, "third", None, false).unwrap();
    c.execute_batch("INSERT INTO grants VALUES('r','src')")
        .unwrap();
    assert_eq!(
        confirm(&c, &u, "src", None, false).unwrap_err().0,
        Code::FORBIDDEN
    );
    c.execute_batch("DELETE FROM grants WHERE user='r'; UPDATE users SET role='user' WHERE id='a'")
        .unwrap();
    assert_eq!(
        confirm(&c, &u, "src", None, false).unwrap_err().0,
        Code::FORBIDDEN
    );
    assert!(exists(
        &c,
        "SELECT 1 FROM grants WHERE user='a' AND library='src'"
    ));
}
