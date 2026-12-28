# First interoperability and inference trials

**Stage 0 is open.** These two Rust programs are independent experiments for trusted synthetic fixtures on a developer workstation. Neither handles a live library. Do not expose the service to a network, reuse a password, use personal media, or point a daily reader at it. There is no migration, upload, web UI, persistence or production worker here.

## Reproduce the smoke test

Tested on Linux x86-64 with Rust 1.100.0. The default build runs without inference dependencies. Use a fresh temporary directory and a local FFmpeg with the Flite filter for this developer fixture. The example writes an EPUB with a nested package, a non-linear contents page and one linear chapter. Run these commands from the repository root.

```sh
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
work=$(mktemp -d)
cargo run --locked -p pagehound-trial --example meadow -- "$work/Meadow.epub"
cargo run --locked -p pagehound-trial -- "$work/Meadow.epub"
ffmpeg -nostdin -loglevel error -f lavfi -i 'flite=textfile=crates/analysis/fixtures/meadow.txt:voice=slt' \
  -c:a aac -b:a 64k -metadata title=Meadow -metadata artist='Ann Author' "$work/Meadow.m4b"
seconds=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$work/Meadow.m4b")
ffmpeg -nostdin -loglevel error -protocol_whitelist file -i "$work/Meadow.m4b" \
  -ar 16000 -ac 1 -f s16le "$work/meadow.pcm"
```

This generates the same text with an alternative voice. FFmpeg, Flite and the media are external to the build. On the test host Flite generated 289.35 seconds. The measurements below use the original synthetic rendition with eSpeak NG en-US, synthesized a paragraph at a time. The M4B duration was 292.370023 seconds, the decoded PCM was 292.385625 seconds and its SHA-256 was `c851bbd05e7034d58afda43cc68f4883569561485843e0279de48ba2e3a03ebb`. A changed voice or decoder can change all acoustic results.

## Listener

```sh
cargo build --locked -p pagehound
export PAGEHOUND_TRIAL_PASSWORD=$(openssl rand -hex 16)
target/debug/pagehound "$work/Meadow.m4b" --seconds "$seconds" --port 38743
```

Use a disposable Android emulator with an explicit serial. Forward its port with `adb -s "$TRIAL_SERIAL" reverse tcp:38743 tcp:38743`. Enter `http://127.0.0.1:38743`, user `dev` and the generated password. Test the Recently Added shelf, Stream, skip, pause, then force-stop and reopen the client. Stop the server with Ctrl+C and discard both the client data and the fixture when done. Never use a public tunnel.

The server binds IPv4 loopback only. It holds one immutable audio snapshot of up to 64 MiB, with title and duration supplied by the fixture. Only one dev login and one playback session are active at a time. Login and refresh return distinct opaque access and refresh credentials. Refresh rotates both. Login replaces the old session. Credentials are memory-only until rotation, logout or shutdown. The public direct-play URL has a random session ID and a 15-minute maximum for new requests. Close, replacement and logout invalidate it immediately for new requests. An in-flight response can drain. This is plain HTTP without production access controls, token expiry, abuse protection, TLS, durable history or stale-write resolution. Sync accepts positions within the declared duration in arrival order. Use only one test client.

### Observations

Compared synthetic requests to a disposable [Audiobookshelf 2.39.0](https://github.com/advplyr/audiobookshelf/releases/tag/v2.39.0) instance with the same recording. Pagehound advertises that compatibility version only for this trial. The official [Android 0.14.3-beta](https://github.com/advplyr/audiobookshelf-app/releases/tag/v0.14.3-beta) APK (code 122, SHA-256 `bfe8e88b4ad856b47814ce82f8267154b77f3759fcd9036c77129c2b71de4395`) ran unmodified on an Android 36 x86-64 emulator. Playback was measured through Android media state and request status, without a listening test.

| Operation | Evidence on Pagehound |
| --- | --- |
| Discovery and login | GET `/status`, POST `/login`, and GET libraries, library and personalized shelf returned 200. The app displayed Meadow. |
| Socket.IO | WebSocket upgrade returned 101. The client sent `auth` with its token and received `init`. Connection indicator turned green and reconnected after restart. No live progress events yet. |
| Direct playback | GET item and POST play returned 200. The Android client built `/public/session/{id}/track/1` independently of the item file URL. It received 200 and 206 responses. Android reported PLAYING, then PAUSED after skipping forward. |
| Position and restart | Session update returned 200. Android reported 20,167 ms paused in the restart run. POST `/api/authorize` returned 200 after a client force-stop. The shelf displayed partial progress without another login. Reusing the current access token as the legacy user token had forced a new login. |
| Additional Rust tests | HEAD, suffix, open, closed and unsatisfiable ranges, fractional seconds, rewind, close, resume, stale requests after close, logout and one-time refresh. The reference accepts fractional seconds and returns OK on sync and close. |

To check redaction run `cargo test --locked -p pagehound -- --nocapture`. The logger emits method, matched path and status such as `GET /public/session/{id}/track/1 206`. An unrecognized path is logged as `unknown`. It omits IDs, arguments and bodies. The reference advertises `/api/items/{item}/file/{ino}` in `audioTracks[0].contentUrl` even though the Android player requests the public session route. Both empty-body and empty-object close calls returned 200 on 2.39.0 and preserved a preceding 23.5-second position. The trial tests both cases.

**Untested or missing** include exact on-device resume after restart, second-device handoff, real refresh in a stream, downloads, offline session upload and conflict handling, multi-track MP3, chapter seeks, search, cover delivery, bookmarks, HLS and the rest of the [client matrix](PLAN.md). No Prologue or physical iPhone result, or second independent Android client result. A compatible server for those clients is still a release gate.

## Native trials

Use the [Zipformer English 20M 2023-02-17 weights](https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/tree/main) including the three INT8 files and tokens.txt. For NVIDIA use [ggml-large-v3-turbo.bin](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo.bin). The trial verifies the exact SHA-256 digests in [engine.rs](../crates/analysis/src/engine.rs) before loading. Keep files immutable. Supply the shared CPU runtime explicitly before enabling Zipformer. Cargo dependencies alone do not pin native archives.

```sh
archive=sherpa-onnx-v2.0.4-linux-x64-shared-lib
curl -fLsS "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/$archive.tar.bz2" -o "$work/runtime.tar.bz2"
echo "aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242  $work/runtime.tar.bz2" | sha256sum -c - &&
  tar -xjf "$work/runtime.tar.bz2" -C "$work"
export SHERPA_ONNX_LIB_DIR="$work/$archive/lib"
export LD_LIBRARY_PATH="$SHERPA_ONNX_LIB_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
# Supply ZIPFORMER as the model directory and TURBO as the model file.
cargo build --release --locked -p pagehound-trial --features zipformer
target/release/pagehound-trial "$work/Meadow.epub" --pcm "$work/meadow.pcm" --zipformer "$ZIPFORMER" --batch 4 --runs 2
```

For the reference RTX 3090, use CUDA 13.1, CMake, libclang and the CUDA compiler on PATH. Adjust the architecture to match different hardware.

```sh
export CUDAARCHS=86 CMAKE_CUDA_ARCHITECTURES=86
cargo build --release --locked -p pagehound-trial --features zipformer,cuda
target/release/pagehound-trial "$work/Meadow.epub" --pcm "$work/meadow.pcm" --whisper "$TURBO" --runs 2
target/release/pagehound-trial "$work/Meadow.epub" --pcm "$work/meadow.pcm" --zipformer "$ZIPFORMER" --batch 4 --whisper "$TURBO" --runs 2
nsys profile --sample=none --cpuctxsw=none --trace=cuda -o "$work/trace" \
  target/release/pagehound-trial "$work/Meadow.epub" --pcm "$work/meadow.pcm" --whisper "$TURBO"
nsys stats --report cuda_gpu_kern_sum "$work/trace.nsys-rep"
```

Static linkage of both engines crashed during ONNX Runtime initialization. Shared linkage worked. Two runs loading shared objects directly from Cargo's output directory crashed during concurrent builds. The binding copies runtime libraries there during builds. Use an independent, immutable runtime path as above and finish building before benchmarking. The subsequent independent trace and both hybrid passes completed. The CUDA flag reports a request only. Check the trace for each hardware build. The current developer CLI cannot enforce the production GPU policy or sandbox.

### Results on synthetic Meadow

The one-chapter Rust word stream and an independent JVM reader produced 1,170 words with identical length-prefixed SHA-256 `0155ab7f5e3afe49a508c6c415c0b15293f18b5aa21b7c02840599386a757036`. The public example reproduces that digest. The trial accepts a bounded subset of well-formed UTF-8 XHTML in an EPUB with simple relative paths. It skips non-linear spine entries. HTML repair, Unicode parity outside this sample, CSS visibility and general reader agreement remain open.

To reproduce the text vector, use the linear XHTML bodies in spine order. Exclude script, style and template elements. Keep inline runs joined and separate blocks and breaks. Convert U+2019 to ASCII apostrophe and code points beyond U+FFFF to spaces. Apply NFKD, Unicode lowercase and combining mark removal. Accumulate ASCII lowercase letters and digits. Allow one apostrophe following a nonempty run if the next character is a lowercase ASCII letter. A digit after an apostrophe starts a new token. Other characters separate tokens. Hash the chapter count followed by each chapter's token count and then each token's byte length and UTF-8 bytes, in order, with SHA-256. All counts and lengths are unsigned 32-bit big-endian. The synthetic vector has one chapter and 1,170 tokens. This describes the trial implementation only.

An i9-12900K ran Zipformer INT8 with one inference thread and either one or four independent streams. Whisper large-v3-turbo ran on an RTX 3090. Nsight Systems recorded Ampere matrix multiply and softmax kernels during Whisper. The CPU-only binary linked no CUDA libraries. Each row uses two passes in one process. The load column includes model verification and initialization. Passes include in-memory recognition and matching. They exclude model load, file I/O, decoding, publishing, transfer and client activation. Runtime varies with host load.

| Profile | Load | First pass | Second pass | Windows with new matches | Distinct timed words |
| --- | ---: | ---: | ---: | ---: | ---: |
| Zipformer, single | 0.39 s | 9.05 s | 8.94 s | 2/21 | 53 |
| Zipformer, batch of four | 0.43 s | 5.92 s | 4.95 s | 2/21 | 53 |
| Whisper | 1.80 s | 5.37 s | 5.21 s | 9/11 | 582 |
| Zipformer then Whisper | 2.09 s | 9.93 s | 11.62 s | 18/21 | 549 |

Zipformer uses 15-second windows and Whisper uses 30 seconds, with a one-second overlap and the last window anchored at the end. The hybrid retries an unsupported 15-second window once. It retried 19 of 21 windows here. A window needs distinctive exact four-word runs contributing at least six words and 45% of recognized words. Only new word indices with nondecreasing times count. A window contributing one new word after overlap can still count. Near-silence is a simple peak test. These counts measure a matching heuristic on repetitive synthetic speech. They cannot establish passage correctness, timing accuracy or speech coverage, and the different window sizes prevent a direct comparison of window fractions.

A separate smoke run on the Flite rendition generated above yielded 289.408 seconds of PCM. Whisper matched 390 distinct timed words in 6 of 10 windows. Zipformer at batch four matched 121 in 5 of 21. Treat these as reproduction checks for that voice. Different builds can produce different speech.

**No profile selected.** No marker files are produced. The server does not invoke inference. Outstanding [analysis gates](ALIGNMENT.md) include human-audited labels, ordinary, full-cast and dramatized recordings, negative pairs, GPU Zipformer, DTW calibration, fail-closed provider detection, sandboxing, resource and failure tests, and whole-book speed including device reuse. No user progress is involved in this trial.
