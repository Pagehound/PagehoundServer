use super::*;

fn speech(ranges: &[std::ops::Range<usize>]) -> Vec<Word> {
    ranges
        .iter()
        .cloned()
        .flatten()
        .enumerate()
        .map(|(i, p)| Word {
            s: format!("term{p}"),
            ms: i as u32 * 250,
        })
        .collect()
}

#[test]
fn one_cut_preserves_only_direct_words_and_the_next_strict_result() {
    let words = (0..2000).map(|p| format!("term{p}")).collect::<Vec<_>>();
    let index = matching::Index::new(&words);
    let spoken = speech(&[200..215, 254..268]);
    let hits = index.hits(&spoken);
    assert!(matching::strict(&hits, &spoken, 190).is_empty());
    let recovered = omission(&hits, &spoken, 190, words.len(), 220., 180.).unwrap();
    let expected = (200..215)
        .chain(254..268)
        .zip(spoken.iter().map(|w| w.ms))
        .collect::<Marks>();
    assert_eq!(recovered, expected);
    let following = speech(&[275..286, 286..320]);
    let hits = index.hits(&following);
    let right = matching::strict(&hits, &following, 190);
    assert!(!right.is_empty());
    assert_eq!(right, matching::strict(&hits, &following, 268));
    assert!(omission(&hits, &following, 190, words.len(), 270., 180.).is_none());
}

#[test]
fn refuse_competing_sparse_or_implausible_matches() {
    let words = (0..2000).map(|p| format!("term{p}")).collect::<Vec<_>>();
    let index = matching::Index::new(&words);
    let recover = |s: &[Word]| omission(&index.hits(s), s, 190, words.len(), 230., 400.);
    for ranges in [
        vec![200..205, 250..265],
        vec![200..215, 250..255],
        vec![200..215, 335..350],
        vec![200..215, 250..265, 300..310],
        vec![250..265, 200..215],
        vec![200..215, 200..215, 250..265],
        vec![20..26, 200..215, 250..265],
        vec![200..215, 250..265, 1700..1710],
        vec![200..207, 250..257, 2100..2140],
        vec![385..395, 430..440],
    ] {
        assert!(recover(&speech(&ranges)).is_none(), "{ranges:?}");
    }
    let mut s = speech(&[200..215, 250..265]);
    let hits = index.hits(&s);
    assert!(omission(&hits, &s, 190, 300, 220., 180.).is_none());
    assert!(omission(&hits, &s, 190, 2000, 200., 60.).is_none());
    assert!(
        omission(
            &[(0, 200), (1, 202), (15, 250), (16, 251)],
            &s,
            190,
            2000,
            220.,
            180.
        )
        .is_none()
    );
    for w in &mut s[15..] {
        w.ms += 8000;
    }
    assert!(recover(&s).is_none());
    for w in &mut s {
        w.ms = 200;
    }
    assert!(recover(&s).is_none());
}

fn window(seq: i64, first: usize) -> Window {
    Window {
        seq,
        ms: seq * 26_000,
        voice: true,
        marks: vec![(first, 100), (first + 10, 3000)],
        veto: false,
    }
}

#[test]
fn require_the_immediate_unchanged_right_neighbor() {
    for (seq, pos, unchanged) in [
        (3, 250, true),
        (2, 210, true),
        (2, 391, true),
        (2, 260, false),
    ] {
        let mut held = window(1, 200);
        held.confirm(&window(seq, pos), unchanged);
        assert!(held.marks.is_empty());
    }
    let mut silent = window(2, 245);
    silent.marks.clear();
    let mut held = window(1, 200);
    held.confirm(&silent, true);
    assert!(held.marks.is_empty());
    let mut held = window(1, 200);
    held.confirm(&window(2, 245), true);
    assert_eq!(held.marks.len(), 2);
}

fn chapters() -> Vec<(f64, String)> {
    vec![
        (0., "Opening Credits".into()),
        (2375., "Closing Credits (Part 2)".into()),
        (2400., "Bonus Chapters Opening Credits".into()),
        (2410., "Another perspective".into()),
        (2590., "Bonus Chapters Closing Credits".into()),
    ]
}

#[test]
fn require_all_terminal_labels_and_veto_continuation_before_pruning() {
    let chapters = chapters();
    let bonus = Bonus::detect(&chapters, 2600.).unwrap();
    for i in [1, 2, 4] {
        let mut invalid = chapters.clone();
        invalid[i].1 = "Intermission".into();
        assert!(Bonus::detect(&invalid, 2600.).is_none());
    }
    assert!(Bonus::detect(&chapters, 3000.).is_none());
    assert!(!bonus.continues(bonus.start, &[(0, 2000)], 2000));
    assert!(bonus.continues(bonus.start + 1, &[(0, 2000)], 2000));
    assert!(!bonus.continues(bonus.start + 1, &[(0, 400)], 2000));
}

fn db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE alignment_rules(job TEXT PRIMARY KEY,version INTEGER,credits_ms INTEGER,bonus_ms INTEGER,veto INTEGER DEFAULT 0);
    CREATE TABLE windows(job TEXT,seq INTEGER,ms INTEGER,voice INTEGER,first_word INTEGER,last_word INTEGER,PRIMARY KEY(job,seq));
    CREATE TABLE cues(job TEXT,ms INTEGER);").unwrap();
    c
}

#[test]
fn only_exclude_whole_unmatched_bonus_windows_after_the_story() -> Result<()> {
    let c = db();
    for i in 0..100 {
        let first = (3..91).contains(&i).then_some(i * 109);
        c.execute(
            "INSERT INTO windows VALUES('a',?,?,1,?,?)",
            params![i, i * 26000, first, first.map(|x| x + 80)],
        )?;
    }
    c.execute_batch("WITH RECURSIVE t(n) AS (VALUES(78000) UNION ALL SELECT n+400 FROM t WHERE n<2360000) INSERT INTO cues SELECT 'a',n FROM t;")?;
    let status = || quality(&c, "a", 2600., 10000);
    assert_eq!(status()?, "mismatch");
    Rules::load(&c, "a", 0, &chapters(), 2600.)?;
    assert_eq!(eligible_voice(&c, "a", 10000)?, (93, 88));
    assert_eq!(status()?, "ready");
    for sql in [
        "UPDATE alignment_rules SET veto=1",
        "UPDATE windows SET last_word=9400 WHERE seq>=88",
        "UPDATE windows SET first_word=9820,last_word=9830 WHERE seq=95",
        "INSERT INTO cues VALUES('a',2400001)",
        "UPDATE windows SET voice=0 WHERE seq<35",
        "DELETE FROM cues WHERE ms BETWEEN 1210000 AND 1390000",
        "UPDATE windows SET first_word=NULL,last_word=NULL WHERE seq<10",
    ] {
        c.execute_batch("SAVEPOINT scenario")?;
        c.execute_batch(sql)?;
        assert_eq!(status()?, "mismatch", "{sql}");
        c.execute_batch("ROLLBACK TO scenario;RELEASE scenario")?;
    }
    Ok(())
}

#[test]
fn interrupted_lookahead_and_veto_are_atomic_and_resumable() -> Result<()> {
    let mut c = db();
    assert!(Rules::load(&c, "old", 17, &chapters(), 2600.)?.is_none());
    let original = Rules::load(&c, "a", 0, &chapters(), 2600.)?.unwrap().bonus;
    assert!(original.is_some());
    let mut held = window(91, 9600);
    held.veto = true;
    let next = window(92, 9700);
    held.confirm(&next, true);
    {
        let tx = c.transaction()?;
        held.record(&tx, "a")?;
        // Simulate a stopped worker before the next strict window commits.
    }
    assert_eq!(eligible_voice(&c, "a", 10000)?, (0, 0));
    assert_eq!(
        Rules::load(&c, "a", 90, &[], 2600.)?.unwrap().bonus,
        original
    );
    let tx = c.transaction()?;
    held.record(&tx, "a")?;
    next.record(&tx, "a")?;
    tx.commit()?;
    assert_eq!(eligible_voice(&c, "a", 10000)?, (2, 2));
    assert!(
        Rules::load(&c, "a", 92, &chapters(), 2600.)?
            .unwrap()
            .bonus
            .is_none()
    );
    Ok(())
}
