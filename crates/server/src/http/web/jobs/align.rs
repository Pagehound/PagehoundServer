use super::*;
#[cfg(any(feature = "speech", test))]
mod adaptation;
#[cfg(feature = "speech")]
mod reference;
#[cfg(feature = "speech")]
mod retrace;
#[cfg(not(feature = "speech"))]
pub(super) fn run(_: &Job) -> Result<&'static str> {
    anyhow::bail!("Model support disabled")
}

#[cfg(any(feature = "speech", test))]
mod matching {
    use pagehound_trial::Word;
    use std::collections::HashMap;
    pub struct Index<'a> {
        phrases: HashMap<&'a [String], Option<usize>>,
    }
    impl<'a> Index<'a> {
        pub fn new(words: &'a [String]) -> Self {
            let mut phrases = HashMap::new();
            for (n, phrase) in words.windows(5).enumerate() {
                phrases
                    .entry(phrase)
                    .and_modify(|p| *p = None)
                    .or_insert(Some(n));
            }
            Self { phrases }
        }
        // Preserve all globally unique hits. A plausible cluster must not hide
        // conflicting evidence when evaluating a possible omission.
        pub fn hits(&self, transcript: &[Word]) -> Vec<(usize, usize)> {
            let tokens: Vec<_> = transcript.iter().map(|w| w.s.clone()).collect();
            tokens
                .windows(5)
                .enumerate()
                .filter_map(|(i, phrase)| self.phrases.get(phrase)?.map(|pos| (i, pos)))
                .collect()
        }
        #[cfg(test)]
        fn matches(&self, transcript: &[Word], after: usize) -> Vec<(usize, u32)> {
            strict(&self.hits(transcript), transcript, after)
        }
    }
    pub(super) fn strict(
        all: &[(usize, usize)],
        transcript: &[Word],
        after: usize,
    ) -> Vec<(usize, u32)> {
        let hits: Vec<_> = all
            .iter()
            .copied()
            .filter(|&(_, pos)| pos >= after)
            .collect();
        let Some(&(_, center)) = hits
            .iter()
            .max_by_key(|(_, p)| hits.iter().filter(|(_, q)| p.abs_diff(*q) < 180).count())
        else {
            return vec![];
        };
        let mut result = vec![];
        let mut next = 0;
        for (i, pos) in hits {
            if pos.abs_diff(center) >= 180 {
                continue;
            }
            for k in 0..5 {
                if i + k >= next && result.last().is_none_or(|&(old, _)| pos + k > old) {
                    result.push((pos + k, transcript[i + k].ms));
                    next = i + k + 1;
                }
            }
        }
        if result.windows(2).any(|w| w[1].0 - w[0].0 > 24)
            || result.len() < 6
            || result.len() * 100 < transcript.len() * 45
        {
            result.clear()
        }
        result
    }
    #[test]
    fn requires_unique_ordered_support() {
        let sample = |s: &str| {
            s.split_whitespace()
                .enumerate()
                .map(|(i, s)| Word {
                    s: s.into(),
                    ms: i as u32 * 400,
                })
                .collect::<Vec<_>>()
        };
        let words = pagehound_trial::text::tokenize(
            "one two three four five six seven one two three four five six seven blue hills roll across the horizon",
        );
        let index = Index::new(&words);
        assert!(
            index
                .matches(&sample("one two three four five six seven"), 0)
                .is_empty()
        );
        assert!(
            index
                .matches(&sample("blue hills roll across the horizon"), 18)
                .is_empty()
        );
        assert_eq!(
            index
                .matches(&sample("blue hills roll across the horizon"), 0)
                .len(),
            6
        );
    }
}
#[cfg(any(feature = "speech", test))]
fn legacy_index(c: &Connection, job: &str, cursor: i64) -> Result<bool> {
    // Persist the version before checkpoint 1. A positive cursor without a
    // version was written by the original ASCII-only worker.
    c.execute(
        "INSERT OR IGNORE INTO word_indexes(job,version) VALUES(?,?)",
        params![job, if cursor > 0 { 1 } else { 2 }],
    )?;
    match c.query_row("SELECT version FROM word_indexes WHERE job=?", [job], |r| {
        r.get::<_, i64>(0)
    })? {
        1 => Ok(true),
        2 => Ok(false),
        _ => anyhow::bail!("Unknown word index"),
    }
}

#[cfg(any(feature = "speech", test))]
fn nearby(mut marks: Vec<(usize, u32)>, expected: f64, tolerance: f64) -> Vec<(usize, u32)> {
    if marks
        .first()
        .is_some_and(|(pos, _)| (*pos as f64 - expected).abs() > tolerance)
    {
        marks.clear()
    }
    marks
}

// The recognition index can include scripts that Words.VERSION=1 ignores.
// Bind a mobile offset only where the normalized tokens actually agree.
#[cfg(any(feature = "speech", test))]
#[derive(Default)]
struct MobileIndex {
    words: usize,
    spine: Vec<Value>,
    offsets: Vec<Option<usize>>,
}
#[cfg(any(feature = "speech", test))]
impl MobileIndex {
    fn section(&mut self, lines: &[String], legacy: bool) -> Result<()> {
        use pagehound_trial::text::words_for_index;
        let mut plain = vec![];
        for line in lines {
            let spoken = words_for_index(line, legacy);
            let local = words_for_index(line, true);
            let same = spoken == local;
            let start = self.words + plain.len();
            ensure!(
                start + local.len() < 800000 && self.offsets.len() + spoken.len() < 800000,
                "Book too large"
            );
            self.offsets
                .extend((0..spoken.len()).map(|i| same.then_some(start + i)));
            plain.extend(local);
        }
        self.words += plain.len();
        self.spine
            .push(json!({"words":plain.len(),"sha256":digest(&plain.join(" "))}));
        Ok(())
    }
}
#[test]
fn mobile_word_offsets_are_bound_to_normalized_text() {
    let mut mobile = MobileIndex::default();
    mobile
        .section(
            &["Café’s ONE 42".into(), "二".into(), "after".into()],
            false,
        )
        .unwrap();
    mobile.section(&["It’s 2".into()], false).unwrap();
    assert_eq!(
        mobile.spine[0],
        json!({"words":4,"sha256":digest("cafe's one 42 after")})
    );
    assert_eq!(
        mobile.spine[0]["sha256"],
        "86671fd3f7225ab2dcb5ee26ef5bcde91561e7493555227b2bf6ceb185ac1973"
    );
    assert_eq!(
        mobile.spine[1]["sha256"],
        "6effe1dfa4fe8853f55b5c6d6f684bdc2ef0237cab451d72e0562342e7de73cc"
    );
    assert_eq!(
        mobile.offsets,
        vec![Some(0), Some(1), Some(2), None, Some(3), Some(4), Some(5)]
    );
}

#[cfg(feature = "speech")]
pub(super) fn run(j: &Job) -> Result<&'static str> {
    use super::models::{self, Model};
    use super::speech::Worker;
    use anyhow::Context;
    use pagehound_trial::text::words_for_index;
    let ebook = j.ebook.as_ref().context("No pair")?;
    let mut epub = media::Package::open(ebook)?;
    let lang = language::language(&j.book, ebook, epub.language.as_deref());
    let device =
        j.c.query_row(
            "SELECT processor FROM timing_tasks WHERE task=?",
            [&j.key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| config(j.c, "processor", "auto"));
    let auto = device == "auto";
    let can_gpu = device != "cpu" && models::gpu_available();
    if !can_gpu && device == "nvidia" {
        anyhow::bail!("GPU not available")
    }
    let mut retry_gpu = can_gpu && auto && !models::room();
    let mut gpu = can_gpu && !retry_gpu;
    let mut checked = Instant::now();
    let cpu = Model::cpu(lang);
    let launch = |on_gpu| Worker::new(j, if on_gpu { Model::Turbo } else { cpu }, lang);
    let mut recognizer = launch(gpu)
        .or_else(|e| {
            if gpu && auto {
                j.check()?;
                retry_gpu = models::retry_auto(&e);
                gpu = false;
                launch(false)
            } else {
                Err(e)
            }
        })
        .map_err(|e| {
            if e.is::<GpuBusy>() || e.to_string().starts_with("Model preparation") {
                e
            } else if device == "nvidia" {
                e.context("GPU initialization failed")
            } else {
                e.context("Model initialization failed")
            }
        })?;
    let legacy = legacy_index(j.c, &j.key, j.cursor)?;
    let mut backup = None;
    let mut words = vec![];
    let mut loc = vec![];
    let mut mobile = MobileIndex::default();
    let mut ends = Vec::with_capacity(epub.spine.len());
    for part in 0..epub.spine.len() {
        let lines = epub.paragraphs(part)?;
        let chapter = epub.linear.binary_search(&part).ok();
        if chapter.is_some() {
            mobile.section(&lines, legacy)?;
        }
        for (para, line) in lines.into_iter().enumerate() {
            let tokens = words_for_index(&line, legacy);
            ensure!(words.len() + tokens.len() < 800000, "Book too large");
            if chapter.is_none() {
                mobile
                    .offsets
                    .extend(std::iter::repeat_n(None, tokens.len()));
            }
            loc.extend(std::iter::repeat_n((part, para), tokens.len()));
            words.extend(tokens);
        }
        ends.push(words.len());
    }
    let ebook_generation = crate::catalog::recording(&ebook.tracks);
    let audio_generation = crate::catalog::recording(&j.book.tracks);
    let spine = serde_json::to_string(&mobile.spine)?;
    // Reusable timings are independent of the reader's pair clock. Bind the
    // current revision on publication. Only v4 jobs still own a public map.
    let pair: i64 = if j.kind == "timing" {
        0
    } else {
        j.c.query_row(
            "SELECT coalesce((SELECT rev FROM native_versions WHERE kind='pair'
            AND user=(SELECT owner FROM work WHERE id=?) AND item=?),0)",
            params![j.key, ebook.id],
            |r| r.get(0),
        )?
    };
    if j.cursor == 0 {
        j.c.execute(
            "INSERT OR IGNORE INTO native_maps VALUES(?,?,?,?,?)",
            params![j.key, ebook_generation, audio_generation, spine, pair],
        )?;
    }
    // Jobs checkpointed by an older worker can finish on the web, but they
    // cannot publish an incomplete, differently indexed map to a device.
    let compatible=j.c.prepare("SELECT 1 FROM native_maps WHERE job=? AND ebook_generation=? AND audio_generation=? AND spine=? AND pair=?")?.exists(params![j.key,ebook_generation,audio_generation,spine,pair])?;
    if !compatible {
        j.c.execute("DELETE FROM native_maps WHERE job=?", [&j.key])?;
    }
    let mut latest: i64 = j.c.query_row(
        "SELECT coalesce(max(ms),-1) FROM native_cues WHERE job=?",
        [&j.key],
        |r| r.get(0),
    )?;
    let index = matching::Index::new(&words);
    let rules = adaptation::Rules::load(
        j.c,
        &j.key,
        j.cursor,
        &media::chapters(&j.book),
        j.book.duration(),
    )?;
    let bonus = rules.as_ref().and_then(|r| r.bonus);
    let prefix = reference::pin(j, epub.reference_prefix(&ends), compatible)?;
    let output = reference::Output {
        loc: &loc,
        mobile: &mobile,
        linear: &epub.linear,
        duration: j.book.duration(),
        compatible,
    };
    let resume_neighbor = j.cursor > 0
        && j.c
            .prepare("SELECT 1 FROM windows WHERE job=? AND seq=? AND first_word IS NOT NULL")?
            .exists(params![j.key, j.cursor])?;
    let mut last = j.c.query_row(
        "SELECT coalesce(max(last_word)+1,0) FROM windows WHERE job=?",
        [&j.key],
        |r| r.get::<_, u32>(0),
    )? as usize;
    let dir = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(j.store.0.join("outputs"))?;
    let tmp = dir.path().join("samples");
    let mut offset = 0.;
    let mut seq = 0;
    for (i, t) in j.book.tracks.iter().enumerate() {
        let mut start = 0.;
        let mut pending: Option<(adaptation::Window, reference::Evidence)> = None;
        let mut left = false;
        while start < t.secs {
            let seconds = (t.secs - start).min(26.);
            seq += 1;
            if seq == j.cursor {
                left = resume_neighbor;
            }
            if seq > j.cursor {
                j.check()?;
                let mut cmd = ffmpeg();
                cmd.args(["-ss", &start.to_string()]);
                let _file = input(&mut cmd, &j.book, i)?;
                cmd.args([
                    "-t",
                    &seconds.to_string(),
                    "-map",
                    "0:a:0",
                    "-ar",
                    "16000",
                    "-ac",
                    "1",
                    "-f",
                    "f32le",
                    "-fs",
                    "1900000",
                ])
                .arg(&tmp);
                j.command(&mut cmd, 60)?;
                let bytes = fs::read(&tmp)?;
                ensure!(
                    (!bytes.is_empty() || seconds < 0.1)
                        && bytes.len() as f64
                            + if start + seconds >= t.secs {
                                96000.
                            } else {
                                32000.
                            }
                            >= seconds * 64000.,
                    "Short read"
                );
                let samples = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|v| f32::from_le_bytes(*v))
                    .collect::<Vec<_>>();
                let voice = samples.iter().filter(|n| n.abs() > 0.008).count() > 640;
                let mut marks = vec![];
                let mut extra = reference::Evidence::default();
                let mut candidate = None;
                let mut unchanged = true;
                let mut veto = false;
                let end_ms = ((offset + start + seconds) * 1000.).round() as i64;
                let can_hold = rules.is_some()
                    && left
                    && seconds == 26.
                    && start + seconds < t.secs
                    && pending.is_none();
                if voice {
                    if retry_gpu && checked.elapsed() >= Duration::from_secs(90) {
                        checked = Instant::now();
                        if models::room() {
                            let next = launch(true);
                            retry_gpu = next.as_ref().is_err_and(models::retry_auto);
                            if let Ok(worker) = next {
                                recognizer = worker;
                                backup = None;
                                gpu = true;
                            } else {
                                j.check()?;
                                if backup.is_some() {
                                    j.profile("CPU · Zipformer INT8 + Whisper base · en")?
                                } else {
                                    j.profile(&format!("{} · {lang}", cpu.label()))?
                                }
                            }
                        }
                    }
                    let mut transcript = recognizer.infer(j, &bytes);
                    if transcript.is_err() && gpu && device == "auto" {
                        j.check()?;
                        gpu = false;
                        recognizer = launch(false).context("Model initialization failed")?;
                        transcript = recognizer.infer(j, &bytes);
                    }
                    let expected = words.len() as f64 * (offset + start) / j.book.duration();
                    let tolerance = (words.len() as f64 * 0.18).max(180.);
                    let mut validated = |mut spoken: Vec<pagehound_trial::Word>| {
                        if legacy && spoken.iter().any(|w| !w.s.is_ascii()) {
                            spoken = spoken
                                .into_iter()
                                .flat_map(|w| {
                                    words_for_index(&w.s, true)
                                        .into_iter()
                                        .map(move |s| pagehound_trial::Word { s, ms: w.ms })
                                })
                                .collect()
                        }
                        let hits = index.hits(&spoken);
                        extra.hear(&hits, &spoken);
                        veto |= bonus.is_some_and(|b| b.continues(end_ms, &hits, last));
                        let strict = matching::strict(&hits, &spoken, last);
                        let result = nearby(strict.clone(), expected, tolerance);
                        if let Some(words) = prefix {
                            extra.observe(
                                words,
                                (offset + start) / output.duration,
                                &hits,
                                &spoken,
                                strict,
                                result.is_empty(),
                            );
                        }
                        if let Some((pos, _)) = pending.as_ref().and_then(|(w, _)| w.marks.last()) {
                            unchanged &= nearby(
                                matching::strict(&hits, &spoken, pos + 1),
                                expected,
                                tolerance,
                            ) == result;
                        }
                        if can_hold && result.is_empty() {
                            candidate = adaptation::omission(
                                &hits,
                                &spoken,
                                last,
                                words.len(),
                                expected,
                                tolerance,
                            );
                        }
                        result
                    };
                    marks = validated(transcript.context(InferenceFailed)?);
                    // Preserve the same matching thresholds on lighter models. Retry
                    // unsupported English speech once, never reuse timing guesses.
                    if !gpu && cpu == Model::Zip && marks.is_empty() && seconds >= 2. {
                        if backup.is_none() {
                            backup = Some(
                                Worker::new(j, Model::Base, lang)
                                    .context("Model initialization failed")?,
                            );
                            j.profile("CPU · Zipformer INT8 + Whisper base · en")?;
                        }
                        if let Some(worker) = backup.as_mut() {
                            marks = validated(worker.infer(j, &bytes).context(InferenceFailed)?);
                        }
                    }
                }
                let ms = ((offset + start) * 1000.) as i64;
                left = !marks.is_empty();
                if marks.is_empty()
                    && let Some(marks) = candidate
                {
                    pending = Some((
                        adaptation::Window {
                            seq,
                            ms,
                            voice,
                            marks,
                            veto,
                        },
                        extra,
                    ));
                    start += seconds;
                    continue;
                }
                let current = adaptation::Window {
                    seq,
                    ms,
                    voice,
                    marks,
                    veto,
                };
                if let Some((held, _)) = pending.as_mut() {
                    held.confirm(&current, unchanged);
                }
                // A pause or crash before this transaction replays the held
                // window. No cursor ever points at a provisional match.
                let tx = rusqlite::Transaction::new_unchecked(j.c, TransactionBehavior::Immediate)?;
                j.checkpoint(
                    ((offset + start + seconds) / j.book.duration() * 100.) as i64,
                    seq,
                )?;
                for (window, extra) in pending.take().into_iter().chain([(current, extra)]) {
                    window.record(&tx, &j.key)?;
                    extra.record(&tx, &j.key, &window)?;
                    let ms = window.ms;
                    for (n, at) in window.marks {
                        output.write(&tx, &j.key, n, ms + i64::from(at), &mut latest)?;
                        last = n + 1;
                    }
                }
                tx.commit()?;
            }
            start += seconds;
        }
        offset += t.secs;
    }
    output.finish(j, prefix)
}
#[cfg(any(feature = "speech", test))]
fn quality(c: &Connection, key: &str, offset: f64, word_count: usize) -> Result<&'static str> {
    let (voice, matched) = adaptation::eligible_voice(c, key, word_count as i64)?;
    distributed(c, key, offset, word_count, word_count, voice, matched)
}

#[cfg(any(feature = "speech", test))]
fn distributed(
    c: &Connection,
    key: &str,
    offset: f64,
    word_count: usize,
    narrated: usize,
    voice: i64,
    matched: i64,
) -> Result<&'static str> {
    let (lo,hi,support)=c.query_row("SELECT coalesce(min(first_word),0),coalesce(max(last_word),0),(SELECT count(*) FROM cues WHERE job=?1) FROM windows WHERE job=?1",[key],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
    let count = word_count as i64;
    if voice == 0
        || count < 30
        || (hi - lo) * 10 < count * 6
        || support * 10 < count * 4
        || !(0.55..=6.5).contains(&(support as f64 / offset))
    {
        return Ok("mismatch");
    }
    let mut prior = -1;
    for n in 1..4 {
        let point = (offset * 250. * n as f64) as i64;
        let radius = (offset * 100.).min(78000.) as i64;
        let hit=c.query_row("SELECT c.ms FROM cues c JOIN windows w ON w.job=c.job AND c.ms>=w.ms AND c.ms<w.ms+26000
            WHERE c.job=?1 AND c.ms>?2 AND c.ms BETWEEN ?3-?4 AND ?3+?4 AND w.first_word IS NOT NULL
            AND abs((w.first_word+w.last_word)*0.5-?5) <= ?6 ORDER BY abs(c.ms-?3) LIMIT 1",
            params![key,prior,point,radius,narrated as i64*n/4,narrated as i64/5],|r|r.get::<_,i64>(0)).optional()?;
        let Some(seq) = hit else {
            return Ok("mismatch");
        };
        prior = seq;
    }
    Ok(if matched * 10 >= voice * 9 {
        "ready"
    } else {
        "mismatch"
    })
}

#[test]
fn publication_requires_distributed_matches() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE windows(job TEXT,seq INTEGER,ms INTEGER,voice INTEGER,first_word INTEGER,last_word INTEGER);
    CREATE TABLE alignment_rules(job TEXT,version INTEGER,credits_ms INTEGER,bonus_ms INTEGER,veto INTEGER);
    CREATE TABLE cues(job TEXT, ms INTEGER);").unwrap();
    for n in 0..4 {
        c.execute(
            "INSERT INTO windows VALUES('a',?1,?1*26000,1,?1*100,?1*100+99)",
            [n],
        )
        .unwrap();
        for at in 0..6 {
            c.execute("INSERT INTO cues VALUES('a',?)", [26000 * n + at * 260])
                .unwrap();
        }
    }
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
    for n in 0..400 {
        c.execute("INSERT INTO cues VALUES('a',?)", [260 * n])
            .unwrap();
    }
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "ready");
    c.execute("DELETE FROM cues WHERE ms BETWEEN 41000 AND 63000", [])
        .unwrap();
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
    c.execute("UPDATE windows SET first_word=NULL,last_word=NULL", [])
        .unwrap();
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
}

#[test]
fn resume_keeps_original_word_offsets() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE word_indexes(job TEXT PRIMARY KEY,version INTEGER NOT NULL);")
        .unwrap();
    assert!(legacy_index(&c, "interrupted", 19).unwrap());
    assert!(!legacy_index(&c, "new", 0).unwrap());
    assert!(!legacy_index(&c, "new", 19).unwrap());
    assert!(nearby(vec![(901, 200)], 100., 180.).is_empty());
    assert_eq!(nearby(vec![(110, 200)], 100., 180.), vec![(110, 200)]);
}
#[cfg(feature = "speech")]
#[test]
fn interrupted_mixed_script_index() {
    use pagehound_trial::text::words_for_index;
    let paragraph = "one 世界 Москва second";
    assert_eq!(words_for_index(paragraph, true), ["one", "second"]);
    assert_eq!(
        words_for_index(paragraph, false),
        ["one", "世", "界", "москва", "second"]
    );
}
