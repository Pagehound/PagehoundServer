use super::*;

fn job<'a>(c: &'a Connection, store: &'a Store) -> Result<Job<'a>> {
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    let j = worker_fixture(c, store);
    c.execute_batch(include_str!("../../../native/schema.sql"))?;
    c.execute_batch(
        "INSERT INTO native_maps VALUES('j','e','a','[]',1);
        INSERT INTO alignment_rules(job,version) VALUES('j',1);",
    )?;
    Ok(j)
}

#[test]
fn stage_only_strict_support_and_veto_a_spoken_tail() {
    let mut e = Evidence::default();
    let words = (0..200).map(|p| format!("w{p}")).collect::<Vec<_>>();
    let index = matching::Index::new(&words);
    let speech = |range: std::ops::Range<usize>| {
        range
            .map(|p| Word {
                s: words[p].clone(),
                ms: p as u32 * 100,
            })
            .collect::<Vec<_>>()
    };
    for (range, missed, veto, staged) in [
        (80..100, false, false, false),
        (80..100, true, false, true),
        (96..115, true, true, false),
        (101..121, true, true, false),
        (100..105, true, false, false),
    ] {
        let spoken = speech(range);
        let hits = index.hits(&spoken);
        let strict = matching::strict(&hits, &spoken, 0);
        let mut evidence = Evidence::default();
        evidence.observe(100, 0.9, &hits, &spoken, strict, missed);
        assert_eq!(veto, evidence.veto);
        assert_eq!(staged, !evidence.marks.is_empty());
    }
    e.observe(
        100,
        0.9,
        &[(0, 101), (1, 102)],
        &speech(0..60),
        vec![],
        true,
    );
    assert!(!e.veto);
    e.observe(
        100,
        0.9,
        &[(0, 101), (8, 117)],
        &speech(0..60),
        vec![],
        true,
    );
    assert!(e.veto);
}

#[test]
fn checkpoint_pins_candidate_and_keeps_ordinary_pass_authoritative() -> Result<()> {
    let c = Connection::open_in_memory()?;
    let store = Store(PathBuf::new());
    let mut j = job(&c, &store)?;
    j.cursor = 1;
    assert_eq!(pin(&j, Some(14000), true)?, None);
    j.cursor = 0;
    c.execute("UPDATE alignment_rules SET bonus_ms=9999", [])?;
    assert_eq!(pin(&j, Some(14000), true)?, None);
    c.execute("UPDATE alignment_rules SET bonus_ms=NULL", [])?;
    assert_eq!(pin(&j, Some(14000), true)?, Some(14000));
    j.cursor = 21;
    assert_eq!(pin(&j, Some(14001), true)?, None);
    assert_eq!(pin(&j, Some(14000), false)?, None);
    let mut held = Window {
        seq: 22,
        ms: 26000,
        voice: true,
        marks: vec![(40, 30)],
        veto: false,
    };
    let stage = || Evidence {
        marks: vec![(10, 25)],
        veto: true,
        heard: vec![],
    };
    let tx = c.unchecked_transaction()?;
    stage().record(&tx, "j", &held)?;
    assert!(!tx.prepare("SELECT 1 FROM reference_windows")?.exists([])?);
    tx.rollback()?;
    held.confirm(
        &Window {
            seq: 23,
            ms: 52000,
            voice: true,
            marks: vec![],
            veto: false,
        },
        true,
    );
    let tx = c.unchecked_transaction()?;
    stage().record(&tx, "j", &held)?;
    tx.commit()?;
    assert!(
        c.prepare("SELECT 1 FROM reference_windows JOIN reference_tails USING(job) WHERE veto=1")?
            .exists([])?
    );
    c.execute("UPDATE work SET state='canceled'", [])?;
    assert!(!c.prepare("SELECT 1 FROM reference_windows")?.exists([])?);
    Ok(())
}

const BODY: usize = 14000;
const FULL: usize = 20000;

// A long reference appendix follows a 100-window recording. After 60% of
// the audio the correct text falls outside the original 18% position band.
fn fixture<'a>(
    c: &'a Connection,
    store: &'a Store,
    out: &Output<'_>,
    spoken: usize,
) -> Result<Job<'a>> {
    let j = job(c, store)?;
    let prefix = pin(&j, Some(BODY), true)?.unwrap();
    let tx = c.unchecked_transaction()?;
    let mut latest = -1;
    for i in 0..100 {
        let start = i * (spoken / 100);
        let strict = (0..140)
            .map(|n| (start + n, n as u32 * 185))
            .collect::<Marks>();
        let marks = nearby(strict.clone(), i as f64 * 200., 3600.);
        let mut extra = Evidence::default();
        extra.observe(prefix, i as f64 / 100., &[], &[], strict, marks.is_empty());
        let w = Window {
            seq: i as i64 + 1,
            ms: i as i64 * 26000,
            voice: true,
            marks,
            veto: false,
        };
        w.record(&tx, "j")?;
        extra.record(&tx, "j", &w)?;
        for (n, at) in w.marks {
            out.write(&tx, "j", n, w.ms + i64::from(at), &mut latest)?;
        }
    }
    tx.commit()?;
    Ok(j)
}

#[test]
fn recover_without_changing_offsets_or_accepting_bad_editions() -> Result<()> {
    let store = Store(PathBuf::new());
    let mobile = MobileIndex {
        words: FULL,
        offsets: (0..FULL).map(Some).collect(),
        spine: vec![],
    };
    let out = Output {
        loc: &(0..FULL).map(|i| (i / 10000, i / 100)).collect::<Vec<_>>(),
        linear: &[0, 1],
        mobile: &mobile,
        duration: 2600.,
        compatible: true,
    };
    let c = Connection::open_in_memory()?;
    let mut j = fixture(&c, &store, &out, BODY)?;
    let count = |c: &Connection, table: &str| {
        c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, u32>(0).map(|v| v as usize)
        })
    };
    assert_eq!(quality(&c, "j", out.duration, FULL)?, "mismatch");
    assert_eq!(count(&c, "reference_windows")?, 39);
    // Even after a long silence the first new cluster cannot jump more
    // than 2,000 words from the last established word (8,539).
    c.execute_batch("SAVEPOINT cap; DELETE FROM reference_windows WHERE seq<77;")?;
    assert!(!out.fill(&c, "j", BODY)?);
    c.execute_batch("ROLLBACK TO cap; RELEASE cap;")?;
    for sql in [
        "UPDATE reference_tails SET veto=1",
        "DELETE FROM reference_windows WHERE seq>=96",
        "DELETE FROM reference_windows WHERE seq=100",
        "DELETE FROM reference_windows WHERE seq BETWEEN 71 AND 82",
        "UPDATE windows SET first_word=NULL,last_word=NULL WHERE seq<=7",
        "DELETE FROM native_cues WHERE word<7500",
    ] {
        let c = Connection::open_in_memory()?;
        let j = fixture(&c, &store, &out, BODY)?;
        c.execute(sql, [])?;
        assert_eq!(out.finish(&j, Some(BODY))?, "mismatch", "{sql}");
        assert_eq!(count(&c, "cues")?, 8540);
        assert_eq!(count(&c, "reference_windows")?, 0);
        assert!(
            !c.prepare("SELECT 1 FROM windows WHERE seq>61 AND first_word IS NOT NULL")?
                .exists([])?
        );
    }
    j.claim = "stale".into();
    assert!(out.finish(&j, Some(BODY)).is_err());
    assert_eq!(count(&c, "reference_windows")?, 39);
    j.claim = "claim".into();
    // A short recognition gap and a later normal match must not prevent
    // native cue insertion on either side of that later match.
    c.execute_batch(
        "DELETE FROM reference_windows WHERE seq BETWEEN 64 AND 67;
        UPDATE windows SET first_word=11060,last_word=11060 WHERE seq=80;
        INSERT INTO cues VALUES('j',2054000,1,110);
        INSERT INTO native_cues VALUES('j',2054000,11060,1,110);",
    )?;
    assert_eq!(out.finish(&j, Some(BODY))?, "ready");
    assert_eq!(count(&c, "native_cues")?, BODY - 140 * 5 + 1);
    assert!(
        c.prepare("SELECT 1 FROM native_cues WHERE word=11059 AND spine=1 AND para=110")?
            .exists([])?
    );
    assert!(
        c.prepare("SELECT 1 FROM native_cues WHERE word=13999")?
            .exists([])?
    );
    assert_eq!(count(&c, "reference_windows")?, 0);
    assert_eq!(out.finish(&j, Some(BODY))?, "ready");
    c.execute("UPDATE reference_tails SET veto=1", [])?;
    assert_eq!(out.finish(&j, Some(BODY))?, "mismatch");
    Ok(())
}

#[test]
fn spoken_appendix_wins_even_when_the_tail_is_vetoed() -> Result<()> {
    let store = Store(PathBuf::new());
    let c = Connection::open_in_memory()?;
    let mobile = MobileIndex {
        words: FULL,
        offsets: (0..FULL).map(Some).collect(),
        spine: vec![],
    };
    let out = Output {
        loc: &vec![(0, 0); FULL],
        linear: &[0],
        mobile: &mobile,
        duration: 2600.,
        compatible: true,
    };
    let j = fixture(&c, &store, &out, FULL)?;
    c.execute("UPDATE reference_tails SET veto=1", [])?;
    assert_eq!(out.finish(&j, Some(BODY))?, "ready");
    assert!(
        c.prepare("SELECT 1 FROM native_cues WHERE word>19000")?
            .exists([])?
    );
    assert!(
        !c.prepare("SELECT 1 FROM reference_tails WHERE merged")?
            .exists([])?
    );
    Ok(())
}
