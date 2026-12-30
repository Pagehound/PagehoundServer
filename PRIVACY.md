# Pagehound Server privacy policy

Last updated December 29, 2026

Pagehound Server is self-hosted. The person or organization running your library controls the server, its backups and access to your data. Pagehound does not send your reading history to the project’s developers. This policy describes the software as distributed. Ask your operator about changes to your installation, hosting providers and log retention.

## What the server keeps

Your account includes your username, a password hash, permissions, library access and session records. The server can also import accounts, library metadata and listening positions from Audiobookshelf.

To resume across devices, Pagehound stores reading and listening positions, completion dates, activity timestamps, playback and download records, and records of offline updates. It also stores your bookmarks and notes, ratings, personal collections and preferences such as your theme. Saved places and bookmarks can include short excerpts so a connected app can find the same passage. These records belong to your account. Anyone with access to the server’s database or backups may be able to read them.

Pagehound indexes the books and recordings in the folders your operator selects. It stores file paths, identifiers, metadata and artwork. Uploads, accepted conversions and changes to shared book information can be visible to other people with access to that library. Library managers can see and control jobs for eligible shared books.

## Private and shared editions

Where enabled, a private upload is visible through Pagehound only to its owner. Your administrator can see storage totals and set limits. The operator can access the underlying files and backups. Pagehound records who contributed a managed upload, its destination, file hashes, size, sharing decisions and confirmation receipts. These records help the server enforce access, recover an interrupted request and reuse identical bytes. Another person's private copy does not appear as a match.

Sharing makes the reviewed editions available to current and future members of the destination library. Downloads can include embedded artwork and metadata from the original files. Personal bookmarks, ratings, history and private catalog edits stay with your account. Pairing a private book with a shared recording keeps the book and its Read Along activity private. An existing timing result may be reused for identical content.

## In your browser and apps

The web interface uses cookies for sign-in and sessions. Reader settings such as font and text size use browser storage. Day & Night mode estimates sunrise and sunset from the browser’s time zone without requesting your location. Session cookies remember the light or dark style and your selected library. The library preference uses an opaque value tied to your sign-in.

Connected apps request books, artwork and audio using your account permissions. They can send progress and other changes back to the server, including after a period offline. They may keep their own copies. Check each app’s privacy policy for details.

Your server and any proxy in front of it receive network requests. Hosting and proxy logs can include IP addresses, request times and URLs. Some listening apps put access tokens in media URLs. Operators should keep those URLs out of logs.

## Read Along and conversion

The server processes ebook text and recorded narration locally to match passages, generate timing data, draw waveforms and convert files. It keeps job status and results on the server. If it needs a speech model, it can download the model from Hugging Face. The model host receives a request for the model, without your book or recording.

## Optional external services

When you search for metadata or artwork, the server sends the search terms, such as a title or author, to Open Library or Audible. It can fetch images from Open Library or Amazon. Theme searches and installations from Open VSX send the search terms or extension identifiers to that service.

These services and their download hosts see the server’s IP address. If you open an external link, such as a cover preview on Open Library, your browser contacts that site directly and shares your IP address.

## Your choices and deletion

You can remove bookmarks and clear ratings on a book’s page. In Account, you can sign out other sessions. Regular sessions expire after 90 days of inactivity. Signing out ends a session. Clearing site data removes browser preferences and cookies. Neither action erases your history on the server.

Deleting a private edition or withdrawing a shared upload ends access through the catalog. Saved places and records of earlier actions may remain. Removing the last reference makes a managed file eligible for cleanup after a 24-hour grace period. Another library's reference, a backup or a downloaded copy can outlive that deletion.

Disabling an account blocks access and preserves its saved data. Some records, including offline sync history, persist after sign-out. Temporary conversions and downloads can expire. Library files, saved records and backups can remain until the operator removes them. Ask your operator about deletion, including retention of backups and logs. Remove downloaded copies from each app separately.

## Children

Pagehound Server is intended for a general audience. The operator chooses who can have an account and which libraries each account can access.

## Contact

For access to your data, corrections or deletion, contact the person or organization that gave you access to this library. For questions about this policy or the Pagehound software, email contact@noli.codes.
