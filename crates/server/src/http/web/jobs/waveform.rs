//! Decode each recording once, in the background and one at a time. This needs
//! neither an ebook nor a speech model, so it also covers unpaired audiobooks.
use super::*;
use crate::catalog::recording;
use anyhow::Context;
use pagehound_trial::waveform::{Levels, RATE};
use std::io::{BufReader, Read};

// A damaged file or a missing mount must not hold up the rest of the library.
pub(in crate::http::web) const RETRY: i64 = 24 * 3_600_000;
// Longer recordings never get a waveform. Readers are told why.
pub(in crate::http::web) const LONGEST: f64 = 360_000.;

pub(super) fn index_next(c: &Connection) -> Result<bool> {
    // An earlier error can leave the previous recording marked as current.
    c.execute(
        "UPDATE waveform_pass SET item=NULL WHERE item IS NOT NULL",
        [],
    )?;
    if !automatic_hours(c) {
        return Ok(false);
    }
    // Start with books someone is waiting for, then recent listening. A
    // requested retry has a zero attempt time.
    let b = c
        .query_row(
            &format!(
                "{} AND i.kind='audio' AND NOT EXISTS(SELECT 1 FROM native_waveforms w
                  WHERE w.item=i.id AND (w.levels IS NOT NULL OR w.tried>?1))
                AND (SELECT sum(t.value->>'secs') FROM json_each(i.tracks) t)<?2
                ORDER BY EXISTS(SELECT 1 FROM native_waveforms WHERE item=i.id AND tried=0) DESC,EXISTS(SELECT 1 FROM work WHERE item=i.id AND kind='align'
                  AND state IN ('queued','running')) DESC,
                  (SELECT max(updated) FROM places WHERE item=i.id) DESC,i.added DESC,i.id LIMIT 1",
                native::profiles::EDITIONS
            ),
            params![now() - RETRY, LONGEST],
            Book::from_row,
        )
        .optional()?;
    let Some(b) = b else { return Ok(false) };
    let generation = recording(&b.tracks);
    // The same files in another library already have the same waveform.
    let copy = c
        .query_row(
            "SELECT levels FROM native_waveforms WHERE generation=? AND levels IS NOT NULL LIMIT 1",
            [&generation],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    let levels = match copy {
        Some(levels) => Some(levels),
        None => {
            c.execute(
                "UPDATE waveform_pass SET item=?,started=?",
                params![b.id, now()],
            )?;
            let since = Instant::now();
            let levels = decode(&b).ok();
            if levels.is_some() {
                // Short clips mostly measure how long the decoder takes to start.
                c.execute(
                    "UPDATE waveform_pass SET speed=CASE WHEN speed=0 THEN ?1
                     WHEN ?2<600 THEN speed ELSE speed*0.7+?1*0.3 END",
                    [
                        b.duration() / since.elapsed().as_secs_f64().max(0.001),
                        b.duration(),
                    ],
                )?;
            }
            levels
        }
    };
    // A scan can retire this item while it decodes. Its row would be unused.
    c.execute(
        "INSERT INTO native_waveforms(item,generation,levels,tried)
         SELECT id,?,?,? FROM items WHERE id=? AND active=1
         ON CONFLICT(item) DO UPDATE SET generation=excluded.generation,
            levels=excluded.levels,tried=excluded.tried",
        params![generation, levels, now(), b.id],
    )?;
    c.execute("UPDATE waveform_pass SET item=NULL", [])?;
    Ok(true)
}

fn decode(b: &Book) -> Result<Vec<u8>> {
    ensure!(
        b.duration() > 0. && b.duration() < LONGEST,
        "Invalid recording"
    );
    let mut levels = Levels::new(b.duration());
    let mut offset = 0.;
    let mut samples = 0;
    for (i, t) in b.tracks.iter().enumerate() {
        levels.seek(offset);
        let mut cmd = ffmpeg();
        let _file = input(&mut cmd, b, i)?;
        cmd.args([
            "-t",
            &t.secs.to_string(),
            "-map",
            "0:a:0",
            "-ar",
            &RATE.to_string(),
            "-ac",
            "1",
            "-f",
            "s16le",
            "pipe:1",
        ]);
        // Even a slow disk decodes far faster than 20 times real time.
        let limit = Duration::from_secs_f64(60. + t.secs / 20.);
        samples += collect(&mut cmd, limit, &mut levels)?;
        offset += t.secs;
    }
    // Tag durations are estimates for some MP3 files. A short track leaves a
    // gap in place, but mostly missing audio is not a waveform.
    ensure!(
        samples as f64 >= b.duration() * f64::from(RATE) * 0.9,
        "Too little audio"
    );
    Ok(levels.finish())
}

// Read on a second thread, so the limit also ends a decoder that goes silent.
// Killing it closes the pipe and releases the reader.
fn collect(cmd: &mut Command, limit: Duration, levels: &mut Levels) -> Result<u64> {
    let mut process = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pipe = process.stdout.take().context("No decoder output")?;
    let since = Instant::now();
    thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut pipe = BufReader::with_capacity(1 << 16, pipe);
            let mut sample = [0; 2];
            let mut count = 0;
            while pipe.read_exact(&mut sample).is_ok() {
                levels.push(i16::from_le_bytes(sample));
                count += 1;
            }
            count
        });
        let status = loop {
            match process.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if since.elapsed() < limit => thread::sleep(Duration::from_millis(50)),
                result => {
                    let _ = process.kill();
                    let _ = process.wait();
                    break result.and(Err(std::io::ErrorKind::TimedOut.into()));
                }
            }
        };
        let count = reader.join().ok().context("Reader stopped")?;
        ensure!(status?.success(), "Cannot decode this recording");
        Ok(count)
    })
}

#[test]
fn decoder_output_is_complete_and_a_silent_decoder_is_stopped() {
    let run = |script: &str, millis: u64| {
        let mut levels = Levels::new(2.);
        let result = collect(
            Command::new("sh").args(["-c", script]),
            Duration::from_millis(millis),
            &mut levels,
        );
        (result, levels.finish())
    };
    // Almost a second at full scale, in writes that end inside a sample.
    let (count, levels) = run(
        "for i in 1 2 3 4 5; do head -c 3199 /dev/zero | tr '\\0' '\\200'; done",
        20000,
    );
    assert_eq!(count.unwrap(), 5 * 3199 / 2);
    assert!(levels[0] > 250 && levels[1] > 250);
    assert_eq!(levels[2..], [0, 0]);
    assert!(run("head -c 16000 /dev/zero; exit 1", 20000).0.is_err());
    // Holding the pipe open, or closing it without exiting, must not block.
    for script in ["exec sleep 60", "exec sleep 60 >&-"] {
        let since = Instant::now();
        assert!(run(script, 200).0.is_err());
        assert!(since.elapsed() < Duration::from_secs(20));
    }
}

#[test]
fn background_pass_reuses_copies_and_never_stalls_on_a_bad_file() {
    let c = Connection::open_in_memory().unwrap();
    let store = Store(PathBuf::new());
    let _job = worker_fixture(&c, &store);
    let track = |digest: &str| {
        json!([{"rel":"missing.mp3","mime":"audio/mpeg","bytes":100,"secs":12.0,"title":"",
            "number":null,"total":null,"disc":1,"discs":null,"digest":digest,"stamp":"",
            "album":"","author":""}])
        .to_string()
    };
    c.execute(
        "UPDATE items SET tracks=? WHERE id='a'",
        [track("original")],
    )
    .unwrap();
    c.execute(
        "INSERT INTO items VALUES('copy','l','copy',1,9,'Title','Author','audio',?),
         ('offline','l','offline',2,9,'Title','Author','audio',?)",
        [track("original"), track("offline")],
    )
    .unwrap();
    let row = |item: &str| {
        c.query_row(
            "SELECT levels FROM native_waveforms WHERE item=?",
            [item],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()
        .unwrap()
    };
    // The book being analyzed goes first, even though the other is newer.
    // Its file is gone, which is recorded so the next book gets its turn.
    assert!(index_next(&c).unwrap());
    assert_eq!(row("a"), Some(None));
    assert_eq!(row("copy"), None);
    assert!(index_next(&c).unwrap());
    assert_eq!(row("copy"), Some(None));
    // An ebook, an unavailable recording and one that is too long are not
    // candidates.
    let long = track("long").replace("12.0", "400000.0");
    c.execute(
        "INSERT INTO items VALUES('long','l','long',1,99,'Title','Author','audio',?)",
        [long],
    )
    .unwrap();
    assert!(!index_next(&c).unwrap());
    assert_eq!(row("long"), None);
    // Someone asked to try this one again, so it goes before the newer book.
    c.execute(
        "INSERT INTO items VALUES('new','l','new',1,99,'Title','Author','audio',?)",
        [track("new")],
    )
    .unwrap();
    c.execute("UPDATE native_waveforms SET tried=0 WHERE item='copy'", [])
        .unwrap();
    c.execute("UPDATE waveform_pass SET item='long'", [])
        .unwrap();
    assert!(index_next(&c).unwrap());
    assert_eq!(row("new"), None);
    let current = "SELECT 1 FROM waveform_pass WHERE item IS NOT NULL";
    assert!(!c.prepare(current).unwrap().exists([]).unwrap());
    assert!(index_next(&c).unwrap());
    assert!(!index_next(&c).unwrap());
    // After a day the failure is tried again. An identical recording that
    // succeeded in the meantime is enough, without reading any file.
    c.execute(
        "UPDATE native_waveforms SET levels=x'0AFF' WHERE item='copy'",
        [],
    )
    .unwrap();
    assert!(!index_next(&c).unwrap());
    c.execute("UPDATE native_waveforms SET tried=1 WHERE item='a'", [])
        .unwrap();
    assert!(index_next(&c).unwrap());
    assert_eq!(row("a"), Some(Some(vec![10, 255])));
    assert!(!index_next(&c).unwrap());
}
