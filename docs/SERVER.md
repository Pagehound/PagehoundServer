# Running Pagehound

Pagehound runs with a local SQLite database and read-only media folders. It needs no upstream library services. For the published images and Docker Compose setup, start with the [quick start](../README.md#run-it-with-docker-compose). This build accepts only schema version 4. It rejects versions 1 through 3 of state and backups from earlier development builds. There is no supported upgrade path between development builds.

## Build and initialize on Linux

The current target is x86-64 Linux with `openat2`. The full build uses Rust 1.100, C and C++ toolchains, Clang with libclang and CMake. Install FFmpeg with ffprobe for audio work and libmobi-tools, util-linux and coreutils for ebook conversion. The container includes those runtime tools. Replace the media path with an existing directory. Keep the state directory on a local filesystem, separate from every media root. The CLI creates it with mode 0700.

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked --version 0.2.131 wasm-bindgen-cli
sh crates/browser/build.sh
cargo build --locked --release -p pagehound-server --features web-ui,speech
ph="$PWD/target/release/pagehound-server"
"$ph" --state ./state init
"$ph" --state ./state library-add Shelf /srv/books
"$ph" --state ./state user-add dev --library Shelf --download < /run/secrets/dev-password
"$ph" --state ./state promote-admin dev
"$ph" --state ./state scan --preview
"$ph" --state ./state scan
"$ph" --state ./state serve
```

Run `sh crates/browser/build.sh` again after changing the browser crate. Omitting `web-ui` leaves only server-rendered pages and native audio controls. For NVIDIA acceleration, build on a host with the CUDA toolkit and use `--features web-ui,cuda`. The default Docker target builds for Linux x86-64 with AVX2. Run `docker build --target cuda -t pagehound:cuda .` to compile the CUDA 13 image on a machine without an NVIDIA GPU. For a narrower build, set the target compute capability with `--build-arg CUDAARCHS=86`. Running it requires an NVIDIA GPU with compute capability 7.5 or newer, a compatible driver and NVIDIA Container Toolkit. Pass `--gpus device=0` to Docker or use the [Compose override](../compose.cuda.yaml).

Supply one line of 12–1024 bytes from a private file or a password manager on standard input. Each `--library` grants access to one named library. Omit `--download` for streaming only. To disable an account and revoke its sessions, run `"$ph" --state ./state user-disable dev`.

Local HTTP defaults to `127.0.0.1:8080`. Other addresses require `serve --bind 0.0.0.0:8080 --cert /path/fullchain.pem --key /path/key.pem`. Connect the listener to the server root using a certificate it trusts. Set `PAGEHOUND_PUBLIC_ORIGIN` to the public HTTPS origin to match the browser origin exactly and display its address on the listener setup page at `/connect`. Serve the web app over HTTPS for its secure cookies. Keep credentials and full request paths out of logs. The playback URL contains a temporary session secret.

## Container

From the source checkout, supply a readable media folder, a TLS certificate and its key. Grant UID 10001 read access to the two TLS files. Keep the key private. Docker initializes the named state volume with the image directory's ownership.

```sh
docker build -t pagehound:dev .
docker volume create pagehound-state
pagehound() {
  docker run --rm --read-only -i -v pagehound-state:/state \
    -v /srv/books:/media:ro pagehound:dev "$@"
}
pagehound init
pagehound library-add Shelf /media
pagehound user-add dev --library Shelf --download < /run/secrets/dev-password
pagehound promote-admin dev
pagehound scan --preview
pagehound scan
docker run --rm --read-only -p 8080:8080 -v pagehound-state:/state \
  -v /srv/books:/media:ro -v /srv/pagehound-tls:/tls:ro pagehound:dev \
  serve --bind 0.0.0.0:8080 --cert /tls/fullchain.pem --key /tls/key.pem
```

## Using the desktop library

Sniff Reader connects through the [native API](NATIVE.md) with the same Pagehound account.

Sign in at `/` with your existing account. On a new installation, promote an enabled reader with `"$ph" --state ./state promote-admin USERNAME` to make Administration available. Imported administrators retain their role. Only an administrator or a manager granted permission to add readers can create accounts. There is no public registration. Open **Administration** from the gear in the header. In **Administration → Users**, select **Add user** or manage an existing account. Use **Administration → Permissions** for role defaults. Managers granted **Add readers** use **Server tools → Add reader**. They can share only their own libraries. Those readers have no downloads or extra privileges until an administrator grants them. Managers can join editions. Conversion also requires downloads. Saving another account signs it out without deleting its progress.

- **Upload a book.** In the web player, open **Library → Upload book**. Choose a shared library, drop one EPUB (128 MiB maximum), one AAC M4B or M4A, or up to 512 ordered MP3 files (8 GiB per audiobook). Include all numbered tracks starting with 1. Check the title, author and order before choosing **Add to library**. Upload the other format separately. Normal edition matching applies. Administrators can upload by default. Assign access in **Users** or set role defaults in **Permissions**.
- Files stay in the private state volume under `uploads`. Each signed-in user can stage one book at a time, up to four across the server. Inactive uploads expire after 30 minutes. Keep at least 1 GiB free beyond pending uploads. The proxy must pass 8 MiB requests. Leaving the upload page cancels unfinished transfers.
- **Find a book.** Use Library to search or filter by format. The server can join unambiguous ebook and audiobook matches. Managers can also open **More options → Join editions** or **Manage editions → Separate editions**. Readers need access to both editions to see a pair.
- **Switch formats.** Use Read or Listen on the book. **Settings → When switching formats** offers Ask me, Keep together and Keep separate. The first two use verified matches where available. A missing match leaves the original places accessible. Bookmark a passage or listening time to add a private note. Undo a removal within one minute.
- **Prepare Read along.** By default, a manager can open a paired book and choose **Analyze editions**. Other readers can request analysis. Follow progress in **Activity**. Managers can pause, resume or cancel work. Analysis resumes from the last saved audio window. Only verified matches can follow narration. A different edition or a dramatization can leave gaps or prevent a match.
- **Convert audio.** Managers with downloads enabled can choose **More options → Convert audio**. Keep an M4B copy under Editions or export a chaptered recording to MP3 or Opus files in a ZIP. The default, **Match source**, targets the recording’s average audio bitrate, weighted by track length. If a track has no bitrate metadata, Pagehound estimates it from file size and duration. MP3 uses the nearest supported rate. Other formats limit the rate to what the encoder supports. Conversions re-encode the audio, so file size and quality can change. Choose a fixed rate under **Audio settings** or set a server default under **Administration → Conversion**. Existing fixed defaults stay in effect. Resuming an audio conversion restarts the encoder. Originals stay in place.
- **Add an EPUB.** Under **Administration → Conversion**, choose **Convert a DRM-free ebook to EPUB**. Preview a reflowable MOBI or AZW3 file from a mounted library, then accept the new edition or discard it. A preview expires after an hour. Accepted copies live under the private state directory.
- **Choose a theme.** Use **Account → Appearance** for Paper & Ink or an installed theme. Choose Light, Dark, System, Day & Night or High contrast. Day & Night estimates sunrise and sunset from the browser time zone without requesting location. Unknown zones use 6 am and 6 pm local time. The same account choices apply on the web and in compatible Pagehound apps. An open web page checks for changes when you return to it and every 30 seconds while visible. It leaves an open theme picker alone. The server sends the saved colors on the first paint. Day & Night remembers only light or dark in a secure session cookie. Before the first estimate, it follows the system. Administrators control installation for managers and readers under **Permissions**. Administrators install themes under **Administration → Themes**. Other users with installation permission use **Server tools → Install a theme**. Installers can search Open VSX or upload a permitted VSIX or JSON color theme. Pagehound imports colors only and never runs extension code.

### Local narration model

Choose Auto, CPU or NVIDIA under **Administration → Analysis**. Auto checks for 3 GiB of free GPU memory before loading Whisper large-v3-turbo. With a busy GPU it starts on CPU and checks again during analysis. If GPU initialization or inference fails, Auto continues on CPU. NVIDIA mode waits for at least 3 GiB of free GPU memory and checks again automatically. You can pause or cancel a waiting job. Hardware and model startup errors still require a retry.

Pagehound prefers the recording’s language, then ebook metadata and finally the EPUB language. English on CPU uses Zipformer INT8 and retries unmatched speech with multilingual Whisper base. Other languages use Whisper base directly. Missing or unknown language tags enable Whisper language detection. Noise, abridgments and differences in editions can reduce coverage. Only supported, sufficiently matched passages become read-along cues.

The first analysis downloads the required weights from fixed Hugging Face revisions into `models/` in the state directory. Downloads are checksum verified before use. The previous `ggml-large-v3-turbo.bin` in the state directory and `PAGEHOUND_MODEL` are still supported for Turbo. To run offline, prepopulate the model cache and set `PAGEHOUND_OFFLINE=1` to disable model downloads. Audio and recognized text stay local. Automatic analysis starts off.

## What to expect

- By default the server scans at startup and every 15 minutes. Administrators can override the interval or request a scan from Library settings. Set `serve --rescan-seconds` to a value from 30 to 86400. Use `scan --preview` to inspect counts without publishing changes. A nonzero exit with skipped or unchanged entries means a scan was incomplete. Check the mount, file permissions, format and tags before trying again.
- Use EPUB, MP3 or AAC audio in M4B or M4A files. Each M4B or M4A file is a separate recording. For a multi-track MP3 book, keep a consistent album and artist in one folder, number tracks from one and include track totals. For multiple discs, include disc numbers and totals. Loose unnumbered files are separate items. Missing totals can make a missing final track impossible to detect. Symlinks inside libraries are excluded.
- The catalog tracks file content and track order. A rename can preserve the item and its progress. A changed recording gets a new identity. Each library publishes in a transaction. An interrupted scan leaves its previous committed state available.
- The Audiobookshelf API subset supports login, browsing, title and author search, direct playback with byte ranges, progress and downloads. Listing pages default to 50 entries and cap at 100. The public connection page ignores browser cookies. Listener API and socket requests reject cookies. Use a dedicated host for listeners that would otherwise send cookies. Play responses provide temporary session URLs for streaming-only users.
- A download starts from the last position this login received in an item, progress or playback response. Its own online moves can advance that position. After another device moves it, a fresh first-track download following a new position read can establish a new starting point. A range retry cannot do that. An offline session stays associated with its original download across sign-outs and restores. Ambiguous or conflicting updates are retained separately. Older listeners cannot identify which download they played. Pagehound allows for a one-minute clock difference. After an earlier copy existed, offline sessions starting within the first minute of a new download or a change to the saved position from online playback may need reconciliation. A late message within an otherwise valid session does not block later updates. An exact return to a previously submitted second within one session can be held if the player gives no ordering information. When another device sends a competing place, open the affected book to compare both listening times and choose which one to keep.
- The Android test used the official 0.14.3-beta client on an API 36 emulator with synthetic files. It streamed across two MP3s, downloaded them, resumed without the server, then synced a position of 94.247 seconds that another client could resume. A second run with the revised progress rules picked up offline in the first track and synced 81.682 seconds in the second. Prologue on iPhone has also been used to verify browsing, covers and direct playback. Other clients and codecs may differ. The [earlier trials](TRIALS.md) are separate binaries.

## Import Audiobookshelf accounts and listening positions

Start with a fresh Pagehound database, add the destination library and scan it. Skip `user-add`. Stop Audiobookshelf and use a consistent read-only copy of its SQLite database. The example maps Audiobookshelf's `/books` into the `audio` folder relative to the root of the Pagehound library called Books.

```sh
"$ph" --state ./state import-abs /import/absdatabase.sqlite --library Books --from-root /books --to-folder audio --preview
"$ph" --state ./state import-abs /import/absdatabase.sqlite --library Books --from-root /books --to-folder audio
```

Preview rolls back the transaction. Import refuses a destination with any users. An unmatched place or unsupported permission cancels the entire import. Each account keeps its username, ID, role and download permission. Locked and inactive accounts both become disabled. This command supports accounts with unrestricted book visibility and local bcrypt logins. All such accounts receive access to the selected destination library. Administration remains local. No plaintext passwords, tokens or login sessions are exported. Pagehound upgrades the imported verifier to Argon2id on successful sign-in for ordinary passwords shorter than 72 bytes.

The importer checks that each saved position belongs to a single audio file at the mapped path with matching byte size, modification time and duration. It preserves seconds, start and update dates, completion status, finish date and visibility in Continue Listening. Multi-file progress, podcasts, bookmarks, collections, reading places and session history are outside this command. Sign in again after switching servers.

## Back up and recover

Use a different high-entropy passphrase for backups. Keep it somewhere safe. The CLI writes an encrypted SQLite snapshot, including users, grants, catalog, progress, bookmarks, verified alignment data, accepted EPUB copies and uploaded books. Allow space for a temporary snapshot and the encrypted archive, including full uploaded audio. Restore verifies those copies and reattaches them to their original book IDs. Back up original media, model and TLS material separately. Mount original libraries at the same paths. Temporary previews and generated audio downloads are excluded. Recreate M4B and ZIP outputs after recovery. For a container, mount a writable backup folder when creating the snapshot and a read-only copy when restoring. Use a new state volume for recovery.

```sh
"$ph" --state ./state backup ./library.age < /run/secrets/backup-passphrase
"$ph" --state ./recovered restore ./library.age < /run/secrets/backup-passphrase
"$ph" --state ./recovered scan --preview
```

Restore with the same library paths. A restore checks database integrity, invalidates old logins and playback sessions, and refuses to overwrite an existing database. Start the recovered service on a separate test port and sign in again to check your books and positions before replacing anything.
