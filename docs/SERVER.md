# Running Pagehound

Pagehound runs with a local SQLite database and optional media folders. It needs no upstream library services. To build and run it with Docker Compose, follow the [quick start](../README.md#run-it-with-docker-compose). This build uses schema version 6. It upgrades version 4 and 5 databases and backups automatically. Older releases cannot open an upgraded database. Back up before the first start. Versions 1 through 3 are unsupported.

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

Sign in at `/` with your existing account. On a new installation, promote an enabled reader with `"$ph" --state ./state promote-admin USERNAME` to make Administration available. Imported administrators retain their role. Only an administrator or a manager granted permission to add readers can create accounts. There is no public registration. Open **Administration** from the gear in the header. In **Administration → Users**, select **Add user** or manage an existing account. Use **Administration → Permissions** for role defaults. Managers granted **Add readers** use **Server tools → Add reader**. They can grant access only to shared libraries they can open. Those readers have no downloads or extra privileges until an administrator grants them. Managers can join editions. Conversion also requires downloads. Saving another account signs it out without deleting its progress.

- **Upload a book.** In the web player, open **Library → Upload book**. Choose an available destination, then drop one EPUB (128 MiB maximum), one AAC M4B or M4A, or up to 512 ordered MP3 files (8 GiB per audiobook). Include all numbered tracks starting with 1. Check the title, author and order before confirming the destination. Upload the other format separately. Normal edition matching applies. Administrators can upload by default. Assign access in **Users** or set role defaults in **Permissions**.
- Files stay in the private state volume under `uploads`. Each signed-in user can stage one book at a time, up to four across the server. Inactive uploads expire after 30 minutes. Keep at least 1 GiB free beyond pending uploads. The proxy must pass 8 MiB requests. Leaving the upload page cancels unfinished transfers.
- **Find a book.** Use Library to search or filter by format. The server can join unambiguous ebook and audiobook matches. Managers can also open **More options → Join editions** or **Manage editions → Separate editions**. Readers need access to both editions to see a pair. Two EPUB files with the same text appear as one book, with both listed under **Editions**. Pagehound compares the text itself after a scan, so another translation stays a separate book. No file is changed or removed.
- **Switch formats.** Use Read or Listen on the book. **Settings → When switching formats** offers Ask me, Keep together and Keep separate. The first two use verified matches where available. A missing match leaves the original places accessible. Bookmark a passage or listening time to add a private note. Undo a removal within one minute.
- **Prepare Read Along.** By default, a manager can open a paired book and choose **Analyze editions**. Other readers can request analysis. Follow progress in **Activity**. You can cancel your own request or analysis. Managers can pause, resume or cancel work. Analysis resumes from the last saved audio window. Only verified matches can follow narration. A different edition or a dramatization can leave gaps or prevent a match.
- **Convert audio.** Managers with downloads enabled can choose **More options → Convert audio**. Keep an M4B copy under Editions or export a chaptered recording to MP3 or Opus files in a ZIP. The default, **Match source**, targets the recording’s average audio bitrate, weighted by track length. If a track has no bitrate metadata, Pagehound estimates it from file size and duration. MP3 uses the nearest supported rate. Other formats limit the rate to what the encoder supports. Conversions re-encode the audio, so file size and quality can change. Choose a fixed rate under **Audio settings** or set a server default under **Administration → Conversion**. Existing fixed defaults stay in effect. Resuming an audio conversion restarts the encoder. Originals stay in place.
- **Add an EPUB.** Under **Administration → Conversion**, choose **Convert a DRM-free ebook to EPUB**. Preview a reflowable MOBI or AZW3 file from a mounted library, then accept the new edition or discard it. A preview expires after an hour. Accepted copies live under the private state directory.
- **Choose a theme.** Use **Account → Appearance** for Paper & Ink or an installed theme. Choose Light, Dark, System, Day & Night or High contrast. Day & Night estimates sunrise and sunset from the browser time zone without requesting location. Unknown zones use 6 am and 6 pm local time. The same account choices apply on the web and in compatible Pagehound apps. An open web page checks for changes when you return to it and every 30 seconds while visible. It leaves an open theme picker alone. The server sends the saved colors on the first paint. Day & Night remembers only light or dark in a secure session cookie. Before the first estimate, it follows the system. Administrators control installation for managers and readers under **Permissions**. Administrators install themes under **Administration → Themes**. Other users with installation permission use **Server tools → Install a theme**. Installers can search Open VSX or upload a permitted VSIX or JSON color theme. Pagehound imports colors only and never runs extension code.

### Managing shared libraries

Open **Administration → Libraries → Add library**. Enter a name and select the members. New libraries accept uploads and books moved from another library. To scan a new folder, register it with `library-add` instead. Adjust membership under **Administration → Users**.

The trash icon opens a review before deletion. For libraries with books, choose one of the following actions.

- **Move to another library** keeps book IDs, saved places and files. The destination’s members get access. Resolve duplicate editions first. Keep the old folder mounted. Pagehound checks moved files there and reserves the folder, but stops discovering new files in it.
- **Remove from Pagehound** retires the editions. Uploaded files enter the normal cleanup queue with a 24-hour recovery period. Pagehound keeps mounted originals unless you turn on **Delete original files** and confirm the file count. The switch requires every scanned file to be available, writable and safe to remove. Read-only mounts keep their original files. Other files and folders stay in place.

Both actions remove the old library's grants, shared collections and library-specific author profiles. Pending file deletions appear under **Libraries**. Retry after the files become available. To cancel pending original deletions, choose **Keep originals**. If a file has already moved into staging, use the listed staging path to recover it. Files already deleted cannot be recovered here. Restoring a backup discards pending deletions. Back up mounted media separately.

### Private and shared libraries

**Administration → Private libraries** turns this on. Existing books and grants remain shared as before. Each reader gets a Private library, even with no shared libraries. A shared library is visible to its current and future members. Only the owner can open a private edition through Pagehound. Server operators with filesystem or backup access can still read it.

Before upgrading, verify a backup on a separate volume and allow room for a copy of legacy uploads. Pagehound verifies files on startup. If you see `Upload verification pending for edition` followed by an ID, that edition stays unavailable. Other books remain accessible. Check the state volume, free space and file permissions. Recover missing or damaged files from a verified backup with the server stopped, preserving their original locations. Restart to retry verification. A previously missing edition stays missing after verification. Initial activation waits for pending checks to clear. Keep the current database and saved places when repairing a file.

1. Before enabling, update connected apps. Older apps continue to see shared books and lose upload access. Audiobookshelf clients remain shared-only.
2. Under **Permissions** set role defaults. Under **Users** change individual permissions and private storage limits. Existing contributors get private uploads at activation unless explicitly denied. Configure private uploads, shared contributions and shared management separately. Contributing also requires access to the chosen shared library.
3. Choose the default upload destination. Shared is the initial default. Opening Upload from the Private view starts in Private. With several eligible shared libraries, select one by name. **Paused** stops new private uploads while protecting existing private books. You can resume later.
4. Set an optional default storage limit. A blank user limit inherits it. Enter `unlimited` for an exception. Files count at their full size against each owner's limit even when the server stores identical bytes once. A lower limit leaves existing books in place.

Open **Filters** beside Search in Library. Choose All books, Shared, Private or a specific shared library. Clear filters keeps your search, library, sort order and layout. A pair counts as finished if either visible edition is finished. A personal collection never grants access. In All books a private EPUB can pair with a shared audiobook, or vice versa. When Pagehound finds one clear complementary edition in a library you can contribute to, the review offers **Keep private** or **Share with** that library. If both files are identical, you can open the shared copy instead. Different translations and recordings stay distinct. Read Along requires a successful analysis and access to both editions.

To share later, open the book or series and review the exact editions and destination. A series selection covers only the listed volumes. Sharing moves each eligible edition. If you leave that library you lose access. Your history, bookmarks, ratings and private edits stay yours. The original file, including its embedded metadata, can be downloaded by members with download permission.

Under **Editions → Manage**, a contributor can move their shared upload back to Private if permitted and within quota. Withdrawal removes the shared upload without making a private copy. Library managers can also withdraw managed uploads. Mounted originals remain under the operator's control. Deleting a private upload releases its quota without deleting the other format. None of these actions can recall copies already downloaded.

### Local narration model

Choose Auto, CPU or NVIDIA under **Administration → Analysis**. Auto checks for 3 GiB of free GPU memory before loading Whisper large-v3-turbo. With a busy GPU it starts on CPU and checks again during analysis. If GPU initialization or inference fails, Auto continues on CPU. NVIDIA mode waits for at least 3 GiB of free GPU memory and checks again automatically. You can pause or cancel a waiting job. Hardware and model startup errors still require a retry.

Pagehound prefers the recording’s language, then ebook metadata and finally the EPUB language. English on CPU uses Zipformer INT8 and retries unmatched speech with multilingual Whisper base. Other languages use Whisper base directly. Missing or unknown language tags enable Whisper language detection. Noise, abridgments and differences in editions can reduce coverage. If a book falls short, Pagehound goes over the whole recording again before giving up. Footnotes read aloud and a long unread index then no longer count against it. Activity shows how much matched. Results from 0.1.7 and earlier stay as they were until you choose **Analyze again**. Only supported, sufficiently matched passages become Read Along cues.

The first analysis downloads the required weights from fixed Hugging Face revisions into `models/` in the state directory. Downloads are checksum verified before use. The previous `ggml-large-v3-turbo.bin` in the state directory and `PAGEHOUND_MODEL` are still supported for Turbo. To run offline, prepopulate the model cache and set `PAGEHOUND_OFFLINE=1` to disable model downloads. Audio and recognized text stay local. Automatic analysis starts off.

### Audiobook waveforms

Pagehound decodes each audiobook once to draw its seek bar. This needs neither an ebook nor a speech model, so it runs even when automatic analysis is off. It uses the CPU for about a minute per ten hours of audio and handles one book at a time, starting with books in analysis and recent listening. After an upgrade the existing library fills in gradually. **Run automatic analysis** also sets the hours for this work. **Activity** shows how many are ready, the time left and any book that needs attention. A file that cannot be decoded keeps a plain seek bar and is tried again after a day, or sooner when you choose **Try again**. Recordings of 100 hours or longer always keep a plain seek bar.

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

Before upgrading, stop writers and test a backup in a fresh state directory. The first start checks legacy uploads and indexes their ordered files by SHA-256 and size. Use a local filesystem that supports hard links and file locks. Keep the entire uploads directory on one filesystem, allow space for migration and leave the original state available until verification. Restart to resume an interrupted migration. If a legacy upload fails verification, the other books stay available. Restore the missing or damaged file and restart. Backups and first activation remain blocked until verification succeeds. Check the library counts, users, grants and saved places on the copy. Enable private libraries only after the clients and recovery checks are ready. Earlier binaries reject the upgraded database. After new writes, pause private uploads and repair forward to preserve new reading progress.

Use a different high-entropy passphrase for backups. Keep it somewhere safe. The CLI writes an encrypted SQLite snapshot, including users, grants, catalog, progress, bookmarks, verified alignment data, accepted EPUB copies and uploaded books. A backup stores each managed object once with the references, ownership and limits needed to restore the libraries. Allow space for a temporary snapshot and the encrypted archive, including full uploaded audio. Restore verifies those copies and reattaches them to their original book IDs. Back up original media, model and TLS material separately. Mount original libraries at the same paths. Temporary previews and generated audio downloads are excluded. Recreate M4B and ZIP outputs after recovery. For a container, mount a writable backup folder when creating the snapshot and a read-only copy when restoring. Use a new state volume for recovery.

```sh
"$ph" --state ./state backup ./library.age < /run/secrets/backup-passphrase
"$ph" --state ./recovered restore ./library.age < /run/secrets/backup-passphrase
"$ph" --state ./recovered scan --preview
```

Restore with the same library paths. A restore checks database integrity, invalidates old logins and playback sessions, and refuses to overwrite an existing database. Start the recovered service on a separate test port and sign in again to check your books and positions before replacing anything.
