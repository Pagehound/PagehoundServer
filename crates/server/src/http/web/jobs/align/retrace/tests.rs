use super::*;
use adaptation::Window;
use pagehound_trial::Word;
use reference::Evidence;

const SPOKEN: usize = 65;

// Run the normal pass over a recording that reads these words of the book.
fn read<'a>(
    c: &'a Connection,
    store: &'a Store,
    words: usize,
    spoken: &[usize],
) -> Result<(Job<'a>, &'static str, i64)> {
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    let j = worker_fixture(c, store);
    c.execute_batch(
        "INSERT INTO native_maps VALUES('j','e','a','[]',1);
        INSERT INTO alignment_rules(job,version) VALUES('j',1);",
    )?;
    let book = (0..words).map(|p| format!("w{p}")).collect::<Vec<_>>();
    let index = matching::Index::new(&book);
    let mobile = MobileIndex {
        words,
        offsets: (0..words).map(Some).collect(),
        spine: vec![],
    };
    let count = spoken.len() / SPOKEN;
    let out = Output {
        loc: &vec![(0, 0); words],
        linear: &[0],
        mobile: &mobile,
        duration: count as f64 * 26.,
        compatible: true,
    };
    let tx = c.unchecked_transaction()?;
    let (mut last, mut latest) = (0, -1);
    for (i, said) in spoken.as_chunks::<SPOKEN>().0.iter().enumerate() {
        let speech = said
            .iter()
            .enumerate()
            .map(|(n, &p)| Word {
                // Anything past the end of the ebook is not in it.
                s: format!("w{p}"),
                ms: n as u32 * 400,
            })
            .collect::<Vec<_>>();
        let hits = index.hits(&speech);
        let mut extra = Evidence::default();
        extra.hear(&hits, &speech);
        let w = Window {
            seq: i as i64 + 1,
            ms: i as i64 * 26000,
            voice: true,
            marks: nearby(
                matching::strict(&hits, &speech, last),
                (words * i) as f64 / count as f64,
                words as f64 * 0.18,
            ),
            veto: false,
        };
        w.record(&tx, "j")?;
        extra.record(&tx, "j", &w)?;
        for (n, at) in w.marks {
            out.write(&tx, "j", n, w.ms + i64::from(at), &mut latest)?;
            last = n + 1;
        }
    }
    tx.commit()?;
    let before = quality(c, "j", out.duration, words)?;
    assert_eq!(before, "mismatch");
    let matched = matched(c)?;
    let verdict = out.finish(&j, None)?;
    assert!(!c.prepare("SELECT 1 FROM heard_windows")?.exists([])?);
    Ok((j, verdict, matched))
}
fn matched(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT count(first_word) FROM windows", [], |r| r.get(0))?)
}

#[test]
fn a_spoken_footnote_cannot_hide_the_remaining_chapters() -> Result<()> {
    let (c, store) = (Connection::open_in_memory()?, Store(PathBuf::new()));
    // The note is printed after the last chapter, and read with its passage.
    let spoken = (0..10400)
        .chain(12025..12090)
        .chain(10400..12025)
        .collect::<Vec<_>>();
    let (_, verdict, before) = read(&c, &store, 12155, &spoken)?;
    assert_eq!((verdict, before), ("ready", 161));
    assert_eq!(matched(&c)?, 185);
    assert!(
        !c.prepare("SELECT 1 FROM native_cues WHERE word>=12025")?
            .exists([])?
    );
    assert!(
        c.prepare("SELECT 1 FROM native_cues WHERE word=12024")?
            .exists([])?
    );
    // Apps and the page both need a place that only moves forward.
    assert!(
        !c.prepare(
            "SELECT 1 FROM (SELECT word,lag(word) OVER (ORDER BY ms) AS old FROM native_cues)
             WHERE word<=old"
        )?
        .exists([])?
    );
    Ok(())
}

#[test]
fn an_unread_index_cannot_push_the_story_out_of_range() -> Result<()> {
    let (c, store) = (Connection::open_in_memory()?, Store(PathBuf::new()));
    let (_, verdict, before) = read(&c, &store, 18000, &(0..14040).collect::<Vec<_>>())?;
    assert_eq!(verdict, "ready");
    assert!(before < 180);
    assert_eq!(matched(&c)?, 216);
    Ok(())
}

#[test]
fn another_book_keeps_its_first_verdict() -> Result<()> {
    let store = Store(PathBuf::new());
    for spoken in [
        // None of it, a fifth replaced, a third never read, and chapters out of order.
        (20000..33000).collect::<Vec<_>>(),
        (0..10400).chain(20000..22600).collect(),
        (0..6500).collect(),
        (6500..13000).chain(0..6500).collect(),
    ] {
        let c = Connection::open_in_memory()?;
        let (_, verdict, before) = read(&c, &store, 13000, &spoken)?;
        assert_eq!(verdict, "mismatch");
        assert_eq!(matched(&c)?, before);
    }
    Ok(())
}

#[test]
fn a_job_started_before_the_upgrade_keeps_its_verdict() -> Result<()> {
    let c = Connection::open_in_memory()?;
    let store = Store(PathBuf::new());
    worker_fixture(&c, &store);
    c.execute_batch(
        "INSERT INTO windows VALUES('j',1,0,1,0,64),('j',2,26000,1,NULL,NULL),('j',3,52000,0,NULL,NULL);
        INSERT INTO heard_windows VALUES('j',2,'[[65,0],[66,400]]');",
    )?;
    let mobile = MobileIndex::default();
    let out = Output {
        loc: &[],
        linear: &[],
        mobile: &mobile,
        duration: 78.,
        compatible: true,
    };
    assert!(!out.retrace(&c, "j")?);
    assert_eq!(matched(&c)?, 1);
    c.execute("UPDATE work SET state='canceled'", [])?;
    assert!(!c.prepare("SELECT 1 FROM heard_windows")?.exists([])?);
    Ok(())
}
