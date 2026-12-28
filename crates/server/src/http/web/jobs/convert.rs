use super::*;

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(['\n', '\r'], " ")
        .replace('=', "\\=")
        .replace(';', "\\;")
        .replace('#', "\\#")
}
pub(super) fn run(j: &Job) -> Result<&'static str> {
    let b = &j.book;
    let dir = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(j.store.0.join("outputs"))?;
    let root = dir.path();
    let chapters = media::chapters(b);
    ensure!(
        !chapters.is_empty() && chapters.len() <= 5000 && b.duration() < 360000.,
        "Invalid recording"
    );
    let mut files = String::new();
    let mut time = 0.;
    // Normalize each source separately. No library filenames enter a concat manifest.
    for (i, t) in b.tracks.iter().enumerate() {
        let mut cmd = ffmpeg();
        let _file = input(&mut cmd, b, i)?;
        let part = format!("{i}.flac");
        cmd.args([
            "-map",
            "0:a:0",
            "-map_metadata",
            "-1",
            "-ar",
            "44100",
            "-ac",
            &j.channels.to_string(),
            "-c:a",
            "flac",
            "-compression_level",
            "0",
            "-t",
            &(t.secs + 1.).to_string(),
        ])
        .arg(root.join(&part));
        j.command(&mut cmd, 14400)?;
        files.push_str(&format!("file '{part}'\nduration {}\n", t.secs));
        time += t.secs;
        j.checkpoint((time / b.duration() * 32.) as i64, 0)?;
    }
    fs::write(root.join("tracks"), files)?;
    let result = root.join("result");
    let mut tags = format!(
        ";FFMETADATA1\ntitle={}\nartist={}\nalbum={}\n",
        escape(&b.title),
        escape(&b.author),
        escape(&b.title)
    );
    let mut zip = if j.kind != "m4b" {
        Some(zip::ZipWriter::new(fs::File::create(&result)?))
    } else {
        None
    };
    for (i, (start, title)) in chapters.iter().enumerate() {
        let end = chapters.get(i + 1).map_or(b.duration(), |x| x.0);
        ensure!(
            end > *start && *start >= 0. && end <= b.duration() + 1.,
            "Chapter outside recording"
        );
        let start = if i == 0 { 0. } else { *start };
        tags.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={:.0}\nEND={:.0}\ntitle={}\n",
            start * 1000.,
            end * 1000.,
            escape(title)
        ));
        if let Some(zip) = zip.as_mut() {
            let name = format!("{:03}.{}", i + 1, j.kind);
            let file = root.join(&name);
            let mut cmd = ffmpeg();
            cmd.current_dir(root).args([
                "-ss",
                &start.to_string(),
                "-f",
                "concat",
                "-safe",
                "1",
                "-i",
                "tracks",
                "-t",
                &(end - start).to_string(),
                "-map",
                "0:a:0",
                "-map_metadata",
                "-1",
                "-metadata",
                &format!("album={}", b.title),
                "-metadata",
                &format!("artist={}", b.author),
                "-metadata",
                &format!("title={title}"),
                "-metadata",
                &format!("track={}", i + 1),
                "-c:a",
                if j.kind == "mp3" {
                    "libmp3lame"
                } else {
                    "libopus"
                },
                "-b:a",
                &format!("{}k", j.bitrate),
                &name,
            ]);
            j.command(&mut cmd, 7200)?;
            zip.start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .large_file(true),
            )?;
            ensure!(
                std::io::copy(&mut fs::File::open(&file)?, zip)? > 0,
                "Empty chapter"
            );
            fs::remove_file(file)?;
            j.checkpoint(32 + (65. * end / b.duration()) as i64, 0)?;
        }
    }
    if let Some(zip) = zip {
        zip.finish()?.sync_all()?;
        ensure!(
            zip::ZipArchive::new(fs::File::open(&result)?)?.len() == chapters.len(),
            "Invalid archive"
        );
    } else {
        fs::write(root.join("tags"), tags)?;
        let mut cmd = ffmpeg();
        cmd.current_dir(root).args([
            "-f",
            "concat",
            "-safe",
            "1",
            "-i",
            "tracks",
            "-f",
            "ffmetadata",
            "-i",
            "tags",
        ]);
        let art =
            j.c.query_row(
                "SELECT cover FROM metadata WHERE item=? AND cover IS NOT NULL",
                [&b.id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .or_else(|| media::artwork(b).ok());
        if let Some(art) = art {
            fs::write(root.join("art.jpg"), art)?;
            cmd.args([
                "-i",
                "art.jpg",
                "-map",
                "0:a:0",
                "-map",
                "2:v:0",
                "-c:v",
                "mjpeg",
                "-pix_fmt",
                "yuvj420p",
                "-disposition:v:0",
                "attached_pic",
            ]);
        } else {
            cmd.args(["-map", "0:a:0"]);
        }
        cmd.args([
            "-map_metadata",
            "1",
            "-map_chapters",
            "1",
            "-c:a",
            "aac",
            "-b:a",
            &format!("{}k", j.bitrate),
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            "result",
        ]);
        j.command(&mut cmd, 43200)?;
        let t = crate::catalog::inspect(root, "result".into(), "m4b", &Default::default())?;
        ensure!(
            (t.secs - b.duration()).abs() < 2. + 0.08 * b.tracks.len() as f64
                && (chapters.len() < 2
                    || t.chapters
                        .as_ref()
                        .is_some_and(|v| v.len() == chapters.len())),
            "Invalid conversion"
        );
    }
    let tx = rusqlite::Transaction::new_unchecked(j.c, TransactionBehavior::Immediate)?;
    j.checkpoint(99, 0)?;
    ensure!(tx.execute("UPDATE work SET state='ready',progress=100,updated=?,expires=CASE WHEN kind IN ('mp3','opus') THEN ? END,claim='' WHERE id=? AND claim=?",params![now(),now()+config(j.c,"zip","7").parse::<i64>().unwrap_or(7)*86400000,j.key,j.claim])?==1,"Claim lost");
    let destination = output(j.store, &j.key);
    fs::rename(result, &destination)?;
    if let Err(error) = tx.commit() {
        let _ = fs::remove_file(destination);
        return Err(error.into());
    }
    Ok("ready")
}
