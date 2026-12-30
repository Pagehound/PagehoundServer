use super::*;

// A v4 map owns its cues, predates analysis_demand and was published at
// the same pair revision for all readers. No v5 worker has ever run here.
fn upgraded() -> Connection {
    let c = setup();
    c.execute_batch(
        "DELETE FROM user_pairs;
        UPDATE items SET library='shared' WHERE id='ebook-alice';
        INSERT INTO pairs VALUES('ebook-alice','audio',1);
        INSERT INTO metadata(item,data,original,revision,updated,source)
            VALUES('audio',json_object('language','English'),'{}',1,0,'fixture');
        INSERT INTO server_options VALUES('auto','yes');
        UPDATE native_versions SET rev=5 WHERE kind='pair';
        DELETE FROM pending_timings;
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated,processor,progress)
            VALUES('old-map','manager','audio','ebook-alice','align','ready',0,0,1,'CPU · Zipformer INT8 · en',100);
        INSERT INTO word_indexes VALUES('old-map',2);
        INSERT INTO alignment_rules(job,version) VALUES('old-map',1);",
    )
    .unwrap();
    let e = book(&c, "alice", "ebook-alice").unwrap();
    let a = book(&c, "alice", "audio").unwrap();
    c.execute(
        r#"INSERT INTO native_maps VALUES('old-map',?,?,'[{"words":120}]',5)"#,
        params![recording(&e.tracks), recording(&a.tracks)],
    )
    .unwrap();
    c.execute("INSERT INTO native_cues VALUES('old-map',1000,1,0,1)", [])
        .unwrap();
    assert_eq!(map(&c, "alice", "ebook-alice").as_deref(), Some("old-map"));
    c
}

#[test]
fn unchanged_grants_and_mounts_restore_the_original_handle() {
    let c = upgraded();
    let e = book(&c, "alice", "ebook-alice").unwrap();
    let a = book(&c, "alice", "audio").unwrap();
    for (lose, restore) in [
        (
            "DELETE FROM grants WHERE user='alice'",
            "INSERT INTO grants VALUES('alice','shared')",
        ),
        (
            "UPDATE items SET active=2 WHERE id='audio'",
            "UPDATE items SET active=1 WHERE id='audio'",
        ),
    ] {
        c.execute_batch(lose).unwrap();
        bind_cached(&c).unwrap();
        automatic(&c).unwrap();
        assert_eq!(map_id(&c, &user("alice"), &e, &a).unwrap(), None);
        assert!(visible(&c, "alice").is_empty());
        c.execute_batch(restore).unwrap();
        bind_cached(&c).unwrap();
        automatic(&c).unwrap();
        assert_eq!(map(&c, "alice", "ebook-alice").as_deref(), Some("old-map"));
        assert_eq!(count(&c, "SELECT count(*) FROM work"), 1);
        assert_eq!(count(&c, "SELECT count(*) FROM timing_tasks"), 0);
    }
}

fn revised() -> Connection {
    let c = upgraded();
    c.execute_batch(
        "UPDATE native_versions SET rev=7 WHERE kind='pair' AND user='manager';
        INSERT INTO pending_timings VALUES('manager','ebook-alice','audio');",
    )
    .unwrap();
    assert_eq!(map(&c, "manager", "ebook-alice"), None);
    c
}

#[test]
fn revised_pair_reuses_v4_cues_with_or_without_a_pending_binding() {
    for pending in [true, false] {
        let c = revised();
        if pending {
            bind_cached(&c).unwrap();
        } else {
            c.execute_batch(
                "DELETE FROM pending_timings;
                INSERT INTO server_options VALUES('processor','nvidia');
                UPDATE work SET processor='NVIDIA · Whisper large-v3-turbo · en';",
            )
            .unwrap();
            automatic(&c).unwrap();
        }
        let handle = map(&c, "manager", "ebook-alice").unwrap();
        assert_ne!(handle, "old-map");
        assert_eq!(map(&c, "alice", "ebook-alice").as_deref(), Some("old-map"));
        assert!(visible(&c, "alice").is_empty());
        automatic(&c).unwrap();
        assert_eq!(
            count(
                &c,
                "SELECT count(*) FROM work WHERE kind='timing' OR state<>'ready'"
            ),
            0
        );
        assert_eq!(count(&c, "SELECT count(*) FROM native_cues"), 1);
        assert_eq!(
            count(
                &c,
                "SELECT count(*) FROM bound_cues WHERE job<>'old-map' AND ms=1000 AND word=1"
            ),
            1
        );
        assert_eq!(
            count(
                &c,
                "SELECT count(*) FROM analysis_demand WHERE pair=7 AND task='old-map'"
            ),
            1
        );
    }
}

#[test]
fn no_rebinding_without_proof_of_generations_model_and_settings() {
    for change in [
        "UPDATE native_maps SET audio_generation='replaced'",
        "UPDATE native_maps SET ebook_generation='replaced'",
        "UPDATE native_maps SET spine='[]'",
        "DELETE FROM native_cues",
        "DELETE FROM word_indexes",
        "UPDATE alignment_rules SET version=0",
        "UPDATE work SET processor=''",
        "UPDATE work SET processor='CPU · Unrecognized · en'",
        "UPDATE work SET processor='CPU · Zipformer INT8 · de'",
        "INSERT INTO server_options VALUES('processor','nvidia')",
        "UPDATE metadata SET data=json_object('language','German')",
    ] {
        let c = revised();
        c.execute_batch(change).unwrap();
        bind_cached(&c).unwrap();
        assert_eq!(map(&c, "manager", "ebook-alice"), None, "{change}");
        assert_eq!(
            count(&c, "SELECT count(*) FROM timing_tasks"),
            0,
            "{change}"
        );
    }
}

#[test]
fn v4_reference_does_not_become_a_cross_upload_cache_hit() {
    let c = revised();
    bind_cached(&c).unwrap();
    c.execute(
        "INSERT INTO user_pairs VALUES('bob','ebook-bob','audio',1)",
        [],
    )
    .unwrap();
    bind_cached(&c).unwrap();
    assert_eq!(map(&c, "bob", "ebook-bob"), None);
    let bob = request(&c, "bob");
    assert_eq!(visible(&c, "bob"), [bob]);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM work WHERE kind='timing' AND state='waiting'"
        ),
        1
    );
}

#[test]
fn stale_ready_job_cannot_block_an_automatic_run_with_unknown_settings() {
    let c = revised();
    c.execute("UPDATE work SET processor=''", []).unwrap();
    bind_cached(&c).unwrap();
    automatic(&c).unwrap();
    assert_eq!(map(&c, "manager", "ebook-alice"), None);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM work WHERE kind='timing' AND state='waiting'"
        ),
        1
    );
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM analysis_demand WHERE task='old-map'"
        ),
        0
    );
}
