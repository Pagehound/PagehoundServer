# Private and shared libraries

Implementation plan for Pagehound Server, web and connected readers. Based on server `36e9eb1`. This describes proposed behavior. Existing installations keep their current catalog until the upgrade is enabled.

## The promise to readers

Every account gets a Private library. Shared means everyone with access to the named library, including future members. Nothing becomes anonymously accessible. Private means only the owner can see the edition through Pagehound. Someone with direct access to the server files or backups can still read them.

**One library screen.** Add All books (default), Shared and Private to the existing filters. Apply the choice before grouping books, authors, series and genres, computing counts, choosing covers or suggesting a missing format. Apply the same scope to search and collection contents.

Personal collections organize books and never grant access. A shared collection cannot include a private edition. Keep progress, ratings, bookmarks, notes, history and collection membership personal when sharing.

**Example.** The household has the Dune audiobook. You upload the EPUB and choose Keep private. You see one book with Read, Listen and, once aligned, Read Along. Other readers see Listen only. Another reader can privately match a different EPUB to that recording. Sharing yours later gives eligible readers access to your edition without replacing anyone's chosen edition or saved place.

| View for the uploader | What appears for this example |
| --- | --- |
| All books | One Dune with a lock on the EPUB in Editions. The book indicates that one format is private. |
| Shared | The household audiobook. It counts once and shows up under missing ebooks in this view. |
| Private | The EPUB. The details page can offer the accessible shared companion with its library name. |

The filter changes browsing, never permissions. Never show a hidden format, a lock representing someone else's book, a blank slot in a stack or a private title in someone else's Activity.

## Upload and sharing decisions

Default to Shared for contributors. Administrators can set Private as the server default. An upload begun inside Private starts private. An explicit destination always wins.

Show only eligible choices. If only one exists, state it in place. With several shared destinations, use the current eligible library or require a named choice. Never guess one by alphabetical order. Never fall back from an intended private upload to shared. Keep the choice for this draft. No silent change of default from the last upload.

Use the existing upload review step. Show the destination while picking and reviewing files. Allow a change without retransmitting an audiobook. Keep title, author, track order and cancel. The final button names where the files will go.

```text
Upload book
Dune
Frank Herbert
Add to     [ Household ]  [ Private ✓ ]

[ Add to Private ]    Cancel
```

When a user confirms a private upload, check for a **confident complementary format** in a library they can both see and contribute to. Check the final edited metadata. Handle EPUB into audiobook and audiobook into EPUB. When there is one clear match, show one decision before publication.

```text
Household has the audiobook

[cover]   Dune
          Frank Herbert

Share your ebook so everyone in Household can read it
and use Read Along once the editions are matched.

[ Keep private ]    [ Share with Household ]
```

- Use the actual library name and complementary format. Reverse the copy for an audiobook. Only offer Read Along when eligible. Say it needs analysis if pending. Never promise success on an unverified alignment.
- Keep private has initial keyboard focus and completes the private upload. Share with Household is an explicit choice and publishes directly there. Back or Escape returns to review. No timeout, default submit, retry or network error can share. A confirmed private choice survives a lost response. Never ask again for that decision. A new file or edited identity is a new decision.
- Skip the prompt for a private-only uploader, hidden or inactive editions, conflicting languages, translators, volume or abridgment, weak evidence, multiple plausible matches or competing destinations. Offer manual sharing later. Use the same match policy for prompting and automatic joining. A matching filename, title alone or fuzzy similarity is insufficient. If the shared library already has this format for the work, omit the suggestion. An exact duplicate in the chosen destination gets an existing-edition action instead of a new upload.
- If a private upload exactly matches an already shared file, offer Open shared edition or Keep private. Separate references to identical bytes count as one visible edition in All books. Preserve each reference and its state, and keep the original library in the scope filters. Never expose another person's private copy.
- Share later from book options, an individual edition, or a series. Preview exact owned formats, destination and skipped duplicates. A series selection is a snapshot of its current eligible private volumes. No future auto-sharing. Publish the reviewed selection in one transaction or return to review if it changed.
- Sharing moves the selected edition into the named library. The uploader retains access through that library's grant. Show that losing the grant ends access. Explain original file downloads and embedded metadata in the library guide. No silent publication of companions, user notes, private metadata overrides or personal artwork. Preview shared metadata. The confirmation names who gains access. A withdrawal cannot recall downloads.

### Visual treatment

Keep the existing Pagehound shell, cover art, Source Serif headings and system sans controls. Use the theme's paper, ink and accent tokens (default light #fcfbf8, #272722, #23594a and dark #211f1c, #f6f2e9, #a8d9c4).

Left-align details and actions, keep one primary action and a visible secondary choice. Use a single lock with accessible text for private formats. Keep the default shelf free of badges. Put scope inside Filters so the book cover stays the focus.

Reuse the existing dialog or replace the review step in an embedded sheet. Avoid nested dialogs and repeated warnings. Keep keyboard focus contained and restore it on dismissal. Stack controls at narrow widths and 200% text. Sniff Reader keeps static black on white, 56 dp targets and paged controls.

## Build order and acceptance gates

Before phase 1, capture pre-upgrade fixtures and run the baseline in phase 6. Keep private writes disabled until the migration, client and recovery gates pass.

### 1. Introduce ownership and permissions

- Add a versioned core migration in `crates/server/src/storage.rs` and `schema.sql`. Give each private library a stable opaque ID, unique immutable owner and explicit kind. Use unique reserved opaque names and roots per owner to satisfy both existing uniqueness constraints. Reserve their namespace after preflight against existing names, accept only shared names in CLI and import lookup, and exclude internal roots from scans. Render Private as a display label only. Disambiguate any existing shared library named Private by showing its shared audience.
- Existing libraries remain shared. Keep existing IDs, grants, account data and mounted paths. Provision once for existing, new and imported users, including accounts created by a manager or the CLI.
- Keep `grants` for shared libraries. Derive private access from ownership. Expose a single effective access view to readers of the catalog. Reject private grants at the database boundary. Replace raw grant checks throughout the core, web, native, CLI, imports and Audiobookshelf compatibility endpoints. Exclude private libraries from admin grant pickers, delegated invitations, exports of shared data, mount discovery and user library counts. Allow accounts with zero shared grants. Deactivation blocks access and preserves ownership. Reusing a username never transfers books.
- Keep independent controls for **Upload privately**, **Contribute to shared libraries** and **Manage shared library**. Apply role defaults and account overrides. Contribution requires a grant to the destination and covers direct shared uploads and promotion of one's own books. Management controls curation of granted shared items. Preserve separate download, conversion, metadata, analysis and invite checks. No management role implies access to another reader's private library.

#### Defaults and limits

- Preserve the existing upload entitlement for shared contributions. Seed private uploads for existing uploaders when enabled. Everyone else needs a grant from an administrator. Preserve existing manager rights.
- Expose optional per-account private storage limits with a server default. Reserve declared logical bytes at staging and settle actual bytes at commit, even for deduplicated files. Retain existing upload limits and disk reserve. Recheck limits when the destination changes. A lower limit blocks new private bytes without deleting books. Show owners usage and limits. Administrators may see totals per account only.
- Disabled accounts retain their files and quota until reactivation or an explicit operator retention decision. Record the contributing account on new managed uploads. Legacy uploads remain unattributed and manager-controlled. Never infer ownership from filenames or reading history.
- **Gate.** Exercise owner, peer, reader without shared grants, contributor, delegated manager, administrator, disabled account and revoked access in both server builds. Prove the only private library each can enumerate or open is their own. Check direct media, range requests, covers, profiles, queues, logs, counters, collections and generated downloads.

### 2. Separate stored bytes from catalog editions

- Keep the existing chunk-based track digest and ordered recording fingerprint in `catalog.rs` for mobile identity, progress and restore. Compute a separate server-side SHA-256 over exact file bytes during ingest. Verify size and hash from completed staging files. For multi-track recordings store an ordered, versioned manifest of track hashes and lengths, including repeated tracks. Different order makes a different recording. Descriptive metadata and filenames never determine file equality.
- Introduce immutable managed files and ordered edition-to-file references. One file can back many independently authorized edition IDs. Keep file names, titles, source paths, covers, account state and rights out of the shared byte record. Only exact bytes may share storage. Deduplicate managed uploads across accounts silently, including individual MP3 tracks. Do not delete, rewrite or rely on a mutable external mount for a private copy. Mounted originals remain externally owned.
- Accept the full upload before looking up reusable storage. Give the same response and logical quota behavior regardless of hidden copies. No hash lookup API, hidden duplicate hints, uploader identity, physical savings or shared cache handles. Enforce same-destination uniqueness under concurrent uploads. Check exact duplicates separately from matching related editions.
- Replace the unique-per-item upload root dependency in `http/catalog.sql`, `storage/uploads.rs` and all file resolvers. Stage, verify, durably install bytes, then atomically commit references and catalog state. Prevent cleanup racing a writer. Recover orphaned staging files on restart. Remove only an authorized reference on deletion. Garbage collect after a grace period and a final check for editions, active readers, jobs, backup pins and recovery references. Never unlink external originals.
- **Gate.** Three accounts upload identical bytes and get independent entries backed by one managed copy. Delete two, then the last. Test racing installs, interrupted writes, reordered tracks, edited tags, different narrators, missing mounts, restore and private quota failures.

### 3. Resolve pairs and Read Along per reader

- Limit global reconciliation to shared editions. Add owner-specific pair choices and separations in `http/web/editions.rs` and the web schema. Resolve one reciprocal visible pair per reader per edition. When an incoming private edition competes with a valid match, offer Use my edition from Editions. Show one work with an edition picker for confirmed alternatives. Leave ambiguous works separate. Never let one reader's private file block another reader's pairing.
- Owners can join or separate their own private editions, including a pair with an accessible shared edition, without manager rights. Store that choice or exclusion for that account only. Persist automatic private pairings too. Resolve explicit owner decisions first, then still-valid private matches, then the accessible shared baseline, then a unique new private match. Only an authorized manager can change the shared baseline by hand.
- Use normalized title and author plus consistent series, sequence, language and edition evidence. Reject contradictions, known abridgments and uncertain translations. Treat a confident catalog match as a candidate for analysis. Require verified timings for Read Along. Use this same resolver for Home, filters, stacks, missing formats, search, groups, playback, sync and job creation. Scope personal edits to their owner. Sharing never replaces a different private preference.
- **Promotion test.** Alice and Bob each have a private EPUB paired with the household recording. Alice shares hers into a library that has no shared EPUB for that book. With auto-match enabled and clear evidence, her EPUB becomes the shared baseline for qualifying readers. Bob keeps his reciprocal private pair. He can select Alice's edition separately, with no second pairing to his recording. The same applies in reverse. Do not replace an existing different shared match without a manager's reviewed choice.

#### Analysis and reuse

- Replace the audio-only uniqueness limit for alignment in `http/web/schema.sql` and the administrator-only background selection in `jobs.rs`. Authorize automatic analysis under the server's auto-analysis policy using an eligible reader's access to both editions. Separate manual permission checks. Revalidate on dispatch, checkpoint and publication. Respect disabled analysis, resource controls and existing failed-job retry policy. Keep conversion scheduling independent.
- Rotate fairly between accounts with pending private jobs and count shared computation once against the worker budget. Return eligible cached results immediately. Someone who supplies the same files might infer prior processing from speed. Document that limitation without exposing who requested the work, when, or where it came from.
- Separate a reusable timing result from the reader's job, pair revision and permissions. Key it on verified EPUB and ordered audio identities plus text extraction, language, model, matching and map versions. Bind only after validating both current editions, generations, pair revision and map quality. Reuse a compatible completed map when shared later. Coalesce equivalent work. A reader canceling, losing access or changing a match only removes that demand. Stop processing if no authorized demand remains. Hide private job details from other readers and managers. Never return an internal cache key or another user's job status.
- **Gate.** Exercise the Dune case above in both directions, two different private translations against one recording, a manager change during analysis, mismatched recordings and an identical reupload. Existing shared pairs, positions, bookmarks, offline updates and valid maps survive. Sharing an unchanged analyzed pair starts zero additional GPU jobs.

### 4. Deliver the upload decision and share-later actions

- Extend `http/web/uploads.rs`, `crates/browser/src/upload.rs` and the native upload contract together. Advertise supported features, allowed destinations, their audience and the effective default. Keep existing begin, chunk, check, publish and cancel routes. Introduce a final review after metadata edits with a server-issued decision ID bound to the login, account, draft, content, metadata, requested destination and visible candidate revision. Retain normal size, lifetime and cancellation limits.
- Replace the fixed `Slot.library` check in begin, chunk, check and `retain_live`. A draft belongs to a live login and stays staged while any eligible upload destination remains, up to the idle limit. Losing the requested grant hides its candidate data and requires a new choice. Never choose another destination for the reader. Release and reserve quota atomically, recheck conflicts and recompute `restoring` on a destination change. Invalidate the old decision. Discard on logout, expiry, cancellation or loss of every upload right.
- On publish, require a reviewed destination and explicit action. For a match, allow only Keep private or Share with the reviewed library. Validate again in the write transaction. Loss of sharing permission must never block a still-authorized private choice. A stale shared target, changed match, changed permission or duplicate returns a specific review result without broadening visibility.
- Write an idempotency receipt in SQLite with the catalog transaction, keyed by server generation, account and operation ID, bound to the request including decision and target. Check it before looking up the temporary draft. After a lost response or restart a retry returns the same result only after checking current access. A different decision cannot reuse it. Restore of a missing item stays pinned to its original identity and audience.

#### Promote into a shared library

- Use the same policy and receipts for previewing and confirming promotion. Preserve edition IDs when moving. Release the owner's private logical quota for promoted editions in that same transaction. Charge it again on a move back. Skipped entries, rolled-back operations and replayed receipts never change usage. Where an exact shared duplicate exists, skip it and keep the private entry and its progress. Offer the existing shared book. Never merge distinct translations or silently combine conflicting saved places. Preserve all existing per-reader state on moves and reauthorize every queued edit.
- Increment a separate audience revision on promotion or withdrawal. Bind title, metadata, portrait, artwork, conversion and catalog edit previews, delayed jobs and queued writes to the original audience and revision. Reject stale edits even from a still-permitted manager. Require review in the new scope. Personal place updates remain independent.
- Check promotion against the destination's missing entries (`active=2`) as well as live copies. A missing match requires a separate explicit restoration to its old shared ID. Leave the private edition and its state intact. Skip such entries in bulk shares and list them for review.
- For an actual move atomically publish only the reviewed fields and cover, strip private edits, original cover history, aliases, hidden file paths and pending previews from the shared record, and retain any personal overrides in owner-only storage. A moved edition must not expose private data through reset, metadata export, source filenames or cover restoration. State plainly that recipients with download rights get the original file, including embedded metadata.
- **Gate.** Test both choices, both directions, cancel, reload, stale review, permissions revoked mid-upload, changing destination without reupload, double tap, lost response, no hidden matches, explicit restore and a mixed series. Check keyboard, screen reader, dark, light, high contrast and layouts at 1440 and 375 px and 200% text.

#### Undo a share and release space

- An owner can **Delete from Private** even after losing upload permission. Confirm the edition and affected formats. Retire the private entry, release its logical quota in the same transaction and detach only its file references. Keep personal progress against the retired ID. Never delete shared companions.
- For a new managed contribution, the recorded uploader with current access can **Move back to Private** after an explicit impact preview. Recheck private permission, quota and target conflicts. If blocked, still offer **Withdraw from shared library** without creating a private copy.
- Managers may withdraw managed uploads from libraries they manage, including legacy uploads. They cannot claim them as their own. Exclude mounted originals. Confirm that withdrawal removes household access and cannot recall prior downloads. A withdrawal without a move retires the shared edition and releases its managed references. A move keeps the edition ID. Never expose other users' activity to the uploader.
- Mark intentional deletions and withdrawals without a move as retired (`active=0`) with a reason. Reserve `active=2` for unintentional missing media. Never offer ordinary restore or revive a retired ID during scan, import or upload. An identical later upload gets a fresh edition ID.
- In either case remove shared memberships, search and artwork projections. Invalidate affected grants to media, tickets, job outputs, maps and catalog pages. Recompute visible pairs and stop now-unauthorized work. Keep other readers' places and marks bound to the old ID, inaccessible until authorized again. Redact inaccessible collection members and history. Never reattach edits to a similar title. Cancel stale sharing decisions. Use the same receipt and concurrency checks as promotion.
- **Gate.** Verify exact quota changes on promotion, rollback, retry and move back. Test an identical reupload after withdrawal alongside a genuinely missing item. Verify withdrawal despite a full quota, promotion then deletion with other byte references, and an offline peer with a bookmark, active stream and pending progress. Confirm that withdrawal never drops the peer's separate private edition or modifies an unrelated pair.

### 5. Update sync and connected apps

- Advertise `privateLibrariesV1` on `GET /v1/info`. Updated clients opt in via `capabilities` at `POST /v1/session` or an authenticated `POST /v1/session/capabilities` for an existing installation. Persist the negotiated scope on the login through preview, activation and refresh. Echo it in account responses. An opt-in never grants permissions. Bind cursors and local cache partitions to that scope. On server migration or a scope transition, reject the old snapshot or cursor with HTTP 410, discard staged pages and fetch a complete catalog. Retain valid pending per-account progress.
- Document capabilities, versioned request examples, visibility per edition, allowed actions, destination selection, review conflicts and reconciliation in `docs/NATIVE.md`.
- Serve a filtered catalog, pair revisions and job status for the requesting account. Scope native versions, invalidations, client receipts, previous positions and cleanup triggers to the affected accounts. Rebuild both old and new companions on a pair change. Use a forced fresh snapshot when visibility changes could leave stale rows or expose removed IDs. Recheck pinned pages, previews, active tickets and asset requests against current rights.
- Replace global pair and job triggers in `http/web/native.rs` and broad delete triggers in `native/schema.sql`. Track effective companion, pair revision and map binding by reader and negotiated client scope. Compare before and after each transition. When the same editions and generations remain paired, preserve both endpoints' pair revisions, map handles, ties, follow choices, previous places and pending operations. Invalidate only readers whose effective pair changed. Hold stale cross-format writes for review. Never apply them to a replacement companion.

#### Client compatibility

- Web and Pagehound Mobile use the same upload decision. Desktop uses it wherever upload is supported. Every client must recognize private scope before private data is sent.
- Older native clients receive the authorized shared catalog only. Once private libraries are enabled, set legacy upload capability to false and require an upgrade for all unnegotiated upload and sharing requests, including in-flight legacy drafts. Before activation keep the existing shared-only flow. Never accept a publication without a decision ID after activation, even from a stale web tab. Older servers keep their existing shared-only flow and never receive a private request.
- Keep private IDs out of legacy and shared-only index responses. Default unnegotiated sessions to shared-only. Bind each snapshot, page, receipt and temporary tool to its login's audience capabilities. Resolve the same pair projection for reads, writes, downloads, position echoes, finish/reset, undo, analysis, maps and conflict responses. For an older client whose visible companion would differ from the owner's active one, return the accessible editions independently. Accept single-edition places only. Disable cross-format effects and hold ambiguous imports. Never replay private receipts to that client.
- Use a separate owner-only virtual audio library for compatible Audiobookshelf clients after validating isolation. Keep it disabled if the client cannot isolate account switches.
- Sniff Reader keeps SD-card books local. Filter only connected content by server scope. Preserve signed-in reader downloads and queued positions across a share. Scope cache entries, maps, search and artwork by account, server and edition. On account switch or loss of rights remove unavailable content from the active view, stop fetching and purge managed copies on next authorized reconciliation. Hold unsent edits for the original account. Never replay under another login. Sharing is online only. Previously downloaded copies cannot be recalled from a disconnected or third-party client.
- **Gate.** Exercise two accounts on one device, offline then reconnect, revoked grants during pagination and playback, full and delta catalog equality, mixed-format counts, library filters, car browsing, author art and Prologue collection membership. Run Alice and Bob's promotion test with queued positions on both devices. Check ties, undo history, revisions and map reuse before and after, with zero extra GPU runs. A legacy finish/reset of shared audio must neither mention nor alter the private EPUB. Verify that an unrelated private upload cannot change a peer's returned books, pair state, suggestions or job list.

### 6. Migrate and release

1. Freeze synthetic pre-upgrade fixtures covering shared libraries, old uploads, mounted items, conversions, imported users, missing editions, active jobs and saved places. Run contract tests before changing behavior. Build all changes behind a server feature switch.
2. Take and prove a restorable backup. Dry-run the migration on a copy. Version the database, views and triggers so earlier servers refuse incompatible state. Support old backups. Inventory legacy upload roots, hash and backfill in restartable batches, compare every track and ID, and keep working old roots until a verified cutover. Budget disk space before copying. Do not run an irreversible cleanup during rollout.
3. Update backup and restore to include each managed object once, all references, private ownership, quotas and required map bindings. Verify integrity, absence of dangling references, unchanged account counts and a clean restore to a new volume. Test interrupted migration, restore generation changes and rescan.
4. Check an upgrade from an unnegotiated native session and a disabled feature with private state already present. After activation, disabling new writes must retain the new visibility checks, fail closed on unsupported requests and still permit withdrawal and deletion. Ensure shared scanners and importers cannot adopt private files.
5. Run Rust default and feature suites, browser checks, native contract and Android screenshot tests. Use synthetic accounts only. Review actual designs with frontend-design and unslop-ui. Get council review of the implementation with migration, privacy, UI and client evidence before deploying.
6. Ship the compatible server first with private writes off, then compatible readers. Pilot on a test instance and compare catalog, permissions, ratings, positions and pair counts against the baseline. Enable by administrator decision. Document settings, sharing consequences, server-operator visibility and retention in the guide and privacy policy.
7. On any isolation failure stop affected reads and writes. For routine rollback disable new private writes, retain protected access to existing data and repair forward. After new writes, never restore an old snapshot over current progress. A full binary rollback requires a verified compatible restore and reconciliation of subsequent writes.

## Completion criteria

No additional shared grants on upgrade. No private information in another account's visible catalog, activities or file responses. No duplicate managed bytes for identical uploads after cleanup. No extra GPU run for an unchanged eligible result. A user can keep a matched upload private, contribute it immediately, or share it later without losing a saved place. Record evidence for each gate before enabling the feature.
