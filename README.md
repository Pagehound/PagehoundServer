<img src="crates/server/src/brand/pagehound.png" width="88" height="88" alt="A hound resting on an open book">

# Pagehound

Pagehound is a self-hosted library for ebooks and audiobooks. Open a book in your browser, read a few pages, then pick up the narration at the passage you just read. If you prefer to keep two places, you can do that per account.

An EPUB and its audiobook share one entry. Pagehound matches the narration to the text on your server. Use Read Along to follow the text as it plays, or listen in an Audiobookshelf-compatible app such as Prologue. When an adaptation skips a passage, Pagehound leaves the two positions available so you can choose where to continue.

[![Continue reading or listening to Alice’s Adventures in Wonderland above a shelf of recent additions.](docs/screenshots/home.jpg)](docs/screenshots/home.jpg)

[More screenshots](#read-listen-and-read-along) · [Server guide](docs/SERVER.md) · [Privacy policy](PRIVACY.md)

## Run it with Docker Compose

Docker Compose builds Pagehound from source for Linux x86-64 with AVX2. Clone the repository and run the setup commands from its root.

```sh
git clone https://github.com/Pagehound/PagehoundServer.git
cd PagehoundServer
```

Create a `.env` file in the repository root with the paths to your books and TLS files. Replace these example paths with yours.

```dotenv
PAGEHOUND_BOOKS=/srv/books
PAGEHOUND_TLS=/srv/pagehound/tls
```

The TLS folder must contain `fullchain.pem` and `key.pem` for your hostname. The container runs as UID 10001 and needs read access to both directories. Keep the private key readable only by the accounts that need it.

The default build uses the CPU. For NVIDIA, add `COMPOSE_FILE=compose.yaml:compose.cuda.yaml` to `.env` before setup. You need a GPU with compute capability 7.5 or newer, a CUDA 13 compatible driver and the NVIDIA Container Toolkit.

### First start

Run these commands once in Bash. To bring existing users and listening positions over from Audiobookshelf, follow the [import guide](docs/SERVER.md#import-audiobookshelf-accounts-and-listening-positions) before creating a user.

```bash
docker compose build pagehound
docker compose run --rm -T pagehound init
docker compose run --rm -T pagehound library-add Books /books
docker compose run --rm -T pagehound scan

read -rs -p 'Admin password (at least 12 characters) ' password
printf '\n'
printf '%s\n' "$password" | docker compose run --rm -T pagehound user-add admin --library Books --download
unset password
docker compose run --rm -T pagehound promote-admin admin
docker compose up -d
```

Open `https://your-hostname:8080` and sign in as `admin`. Create other accounts under **Administration → Users**. There is no public sign-up page.

The books folder is mounted read-only. The `state` volume holds accounts, progress, bookmarks, uploads and analysis results. [Back it up](docs/SERVER.md#back-up-and-recover) before upgrading. Keep a separate backup of the books folder.

## Read, Listen and Read Along

<p>
  <a href="docs/screenshots/library.jpg"><img src="docs/screenshots/library.jpg" width="49%" alt="Browse ebooks and audiobooks on the same shelf"></a>
  <a href="docs/screenshots/book.jpg"><img src="docs/screenshots/book.jpg" width="49%" alt="A paired book with Read, Listen and Read Along controls"></a>
</p>

- **Add books.** Point Pagehound at EPUB, M4B, M4A or MP3 files, or choose **Library → Upload book**. Keep numbered MP3 tracks together in one folder per audiobook.
- **Keep a book private.** When [private libraries](docs/SERVER.md#private-and-shared-libraries) are enabled, choose who can open each upload. A private ebook can use a shared audiobook for Read Along. Everyone else still sees just the audiobook.
- **Pair editions.** Pagehound joins clear matches automatically. To pair two editions yourself, open a book and choose **More options → Join editions**.
- **Prepare Read Along.** Choose **Analyze editions** on a paired book. The first analysis downloads the speech model. Audio and text stay on the server. You can keep reading or listening while it runs and check progress in **Activity**.
- **Connect a listening app.** Choose Audiobookshelf in the app and enter the same HTTPS address and credentials. Pagehound implements the [listener features listed here](docs/SERVER.md#what-to-expect). Some clients and offline workflows still need testing.

<p>
  <a href="docs/screenshots/player.jpg"><img src="docs/screenshots/player.jpg" width="49%" alt="Dark audiobook player with a waveform and chapter list"></a>
  <a href="docs/screenshots/read-along.jpg"><img src="docs/screenshots/read-along.jpg" width="49%" alt="Read Along in dark mode with a marker beside the narrated paragraph"></a>
</p>

The sample library uses [Standard Ebooks](https://standardebooks.org/ebooks) covers and [text](https://standardebooks.org/ebooks/lewis-carroll/alices-adventures-in-wonderland/john-tenniel), [LibriVox cover art](https://archive.org/details/alices_adventures_1005_librivox) and synthetic narration.

## Build from source

```sh
docker build -t pagehound:local .
docker build --target cuda -t pagehound:local-cuda .
docker buildx build --target checks --output type=cacheonly .
```

The [server guide](docs/SERVER.md) covers native Rust builds, model selection, permissions, conversion and recovery.

Pagehound's original source code is licensed under the [GNU Affero General Public License v3.0 only](LICENSE) (AGPL-3.0-only). See [NOTICE](NOTICE) for artwork, fonts and third-party software.
