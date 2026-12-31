# Pagehound native API v1

Use HTTPS and JSON. Send the access token as `Authorization: Bearer …` on each authenticated request. Clients must keep tokens on the configured origin, reject redirects and omit cookies. Paths returned by the server start at the origin root.

## Signing in

1. `GET /v1/info` returns `product` (Pagehound), `version` (1), `instance` (stable ID) and `generation` (positive 64-bit integer). A restore changes the generation and revokes existing logins.
2. `POST /v1/session` accepts `username`, `password` and optional `preview: true`. A preview issues a 15-minute access token for the account, catalog and item comparison. It has no refresh token, file access or editing rights.
3. Confirm the preview with `POST /v1/activate`. Discard it with `POST /v1/logout`. Activation consumes the preview. A normal session or activation includes `accessToken` and `refreshToken`.
4. `POST /v1/refresh` accepts `refreshToken` and rotates both tokens. Serialize refreshes per login. Access tokens last an hour. Each normal login expires after **90 days of inactivity** independently of other devices. On expiry preserve local changes and require sign-in to the same account.
5. `GET /v1/me` returns discovery fields, `userId`, `username`, `libraries` (ID and name), `download`, `analyze`, `manage`, `metadata`, `markRead` and `finishRevision`. These fields also accompany session and catalog responses. Scope local state by server origin, instance, generation, user ID and the installation's own binding.

The same responses include effective `admin`, `invite`, `upload`, `convert` and `install` flags. Only show Add reader to a non-admin with `invite`. Admins use Administration. Check the rights of the current user whenever the catalog changes. Missing optional flags on older servers mean the feature is unavailable.

### Private libraries v1

When `GET /v1/info` advertises `privateLibrariesV1: true`, include `"capabilities":["privateLibrariesV1"]` in `POST /v1/session`. For an existing app login or a preview, POST `{"capabilities":["privateLibrariesV1"]}` to `/v1/session/capabilities` with the bearer token. The result is an account. Negotiation applies to this login through activation and token refresh. It grants no additional permissions. Close old tool sessions and discard their tickets when upgrading.

Check the account response before showing private controls. The example below omits unrelated account fields.

```json
{
  "privateLibrariesV1": true,
  "upload": true,
  "libraries": [
    {"id":"s1","name":"Household","visibility":"shared"},
    {"id":"p9","name":"Private","visibility":"private"}
  ],
  "uploadOptions": {
    "enabled": true,
    "defaultPrivate": false,
    "usedBytes": 12345,
    "quotaBytes": null,
    "destinations": [
      {"id":"s1","name":"Household","visibility":"shared"},
      {"id":"p9","name":"Private","visibility":"private"}
    ]
  }
}
```

`enabled` includes paused installations. Display only current `destinations` as upload choices. A null quota means unlimited. A missing destination, an unavailable private default or a stale selection requires a new choice. Never turn it into a shared upload. An explicit choice wins. An upload started from Private defaults to Private. Otherwise use `defaultPrivate`, then the current eligible shared branch or the sole shared destination. Ask when there are several possibilities. Use IDs and visibility for decisions. Names are for display.

Every negotiated edition carries `libraryId`, `visibility` and an integer `audienceRevision`. Active sessions may also receive `sharingActions`. Apply **All books**, **Shared** or **Private** before grouping works, counting, searching, selecting covers or computing missing formats. Include only shared branches in any extra branch picker. Keep private and shared references separate when their ordered file hashes and byte lengths agree. Show a single work in All books. Pairing and Read Along still require a server-confirmed companion and authorized timing data.

Partition saved catalogs, pages, artwork and temporary files by origin, instance, generation, account and negotiated scope. On a scope transition discard staged pages and refresh the entire catalog. A previous cursor or snapshot may return 410. Preserve eligible queued changes for the original account. Reconcile before exposing cached data after an account switch. Stop presenting and fetching withdrawn editions, drop inaccessible managed copies and hold stale cross-format edits for review. A new audience may still contain the same edition and pair. Keep their places and valid downloads in that case.

An older server with no capability uses the original shared upload flow. A newer server keeps unnegotiated logins shared-only. After activation they cannot upload, including an in-flight draft. A hidden companion does not participate in finish, reset, migration or following on those clients. Audiobookshelf-compatible routes stay shared-only even with a negotiated bearer.

### Reporting activity

Send `POST /v1/session/activity` with bearer authorization and a **zero-byte body** on foreground entry and deliberate use, including reading downloaded books. Success returns `200 {"ok":true}`. Coalesce bursts and include the final interaction. Refresh once on 401 as usual. A preview cannot report activity. Older servers may return 404 or 405, which clients can ignore.

Each accepted report starts another 90 days on the server clock. New edits and position receipts, playback GETs (including ranges), settings saves and interactive management commands also count. Token rotation, catalog reads, polls, receipt replays and socket checks alone leave the deadline unchanged. Never send a periodic heartbeat. A device offline for 90 days must sign in again. Signing out or revoking a login still takes effect immediately.

The first upgrade grants existing valid ordinary logins one full window because previous versions did not track last use. Browsers need a qualifying visit before their previous cookie expires to receive the longer cookie. Preview and embedded tool grants keep their shorter limits.

## Account appearance

`GET /v1/appearance` needs a normal session. It returns the account’s current choices and every installed theme. Here is a response from a server with only Paper & Ink.

```json
{
  "revision": "opaque",
  "mode": "system",
  "theme": "",
  "night": "same",
  "defaultTheme": "paper",
  "themes": [{
    "id": "paper",
    "name": "Paper & Ink",
    "light": {"background":"#fcfbf8","text":"#272722","accent":"#23594a","generated":false},
    "dark": {"background":"#211f1c","text":"#f6f2e9","accent":"#a8d9c4","generated":false}
  }]
}
```

- `theme` is a theme ID or an empty string to follow the server default. `night` can also be `same` to follow the main choice. Keep these values as selected so future changes to the default take effect.
- `mode` is `light`, `dark`, `system`, `day` or `contrast`. Each device resolves System and estimates sunrise and sunset locally for Day & Night. High contrast overrides both palettes.
- Each color is a six-digit RGB literal. The server supplies any missing variant and sets its `generated` flag. Treat names as text. Apps never need an extension package.

To save, send only `revision`, `mode`, `theme` and `night` in a JSON object to `PUT /v1/appearance`. A successful response includes the full updated appearance and the revision for the next save. HTTP 409 means the account choices or available themes changed. Fetch the latest settings and let the user review their draft before trying again. HTTP 400 indicates an invalid choice. Installing a theme still requires separate permission.

Refresh when returning to the foreground and periodically while visible. Appearance changes are independent of library snapshots, position updates and playback. Older servers return HTTP 404. Keep using the built-in appearance in that case.

## Reading preferences

`GET /v1/reading` returns the current account’s `revision` (opaque string), `follow` (`ask`, `apart` or `together`) and `highlight` (boolean paragraph marker). They default to Ask and off. A pair’s own setting takes precedence. Older servers return 404.

Send those three fields with the revision you saw to `PUT /v1/reading`. The response is the updated object. Both endpoints need a normal sign-in. On 409 reload and let the reader decide. A change to the switching default requires a new catalog snapshot. A marker-only change leaves cached positions and revisions valid. Refresh reading preferences when returning to the app. Appearance and the finish preference are stored separately.

## Synchronizing a library

Fetch `GET /v1/catalog`. Keep requesting the returned `cursor` until it is null. Each response contains up to 50 editions. Stage the whole snapshot before publishing it locally. Keep the first page's `collections` list, including private and shared collections. Each has `id`, `name`, `shared`, `revision` and an ordered `items` array of edition IDs.

Send the preceding `snapshot` as `since` to either `/v1/catalog` or `/v1/changes` for deltas. Keep `since` fixed across pages. Replace full edition records from `items` and remove IDs in `removed`. A deleted bookmark disappears from the replacement edition. A changed or invalid cursor returns HTTP 410. Discard that partial response and request a fresh snapshot. A grant change also requires a fresh snapshot.

`GET /v1/items/{id}` returns a single edition. Each EPUB or recording has an opaque ID and a content generation. `pair` is the authorized companion ID, if any. `tied` is true only for a verified match of both current places, the pair and map, with no unresolved hold. A user's `place`, `rating`, `bookmarks`, `follow` and held listener candidates travel with the edition. `GET /v1/bookmarks?item={id}` returns only that edition's personal bookmarks.

The `cover`, contributor portraits and ordered `tracks[].path` are authenticated paths. Stream-only accounts get playback paths for audio and an empty EPUB path. Original files support byte ranges and ETags. Recheck permissions before using downloaded media. A path alone does not confer access.

The track field `sha256` is the scanner's block digest. Hash the ASCII decimal byte count, a colon and the consecutive lowercase hexadecimal SHA-256 digests of 524288-byte blocks. The final block can be shorter. Hash the ordered track digests joined by a vertical bar to obtain the edition generation. Both outer hashes are SHA-256 encoded as lowercase hex.

## Browsing the library

Each edition includes `seriesList`, an ordered array of objects with string fields `id`, `name` and `number`. Group by ID and sort numeric sequences as numbers. Two series can have the same name. The original `series` and `number` describe the first entry. Use these for older servers. Editions also supply `tags` and `genres` as arrays of strings and `subtitle`, `isbn`, `asin`, `publisher`, `publishedYear` and `language` as strings. Missing text is empty. On upgrade an old snapshot or cursor returns 410 once. Fetch the full catalog and keep pending edits.

Count a reciprocal pair once per group, including when only its audio edition belongs to the group. Keep both edition IDs for edits. Shared collections are read-only.

Each edition lists `copies`, the IDs of other EPUB editions the reader can open that hold the same text. Older servers omit it. Show an edition, its `pair` and all their `copies` as one book everywhere: library, Home, search, series, collections, authors, counts and missing-format filters. Follow links in both directions and through each other, since one edition can arrive before the other. Ignore IDs that are not in the catalog. Lead with the copy that has a `pair`, then the one opened most recently. List every edition on the book's page so either file stays available. A copy keeps its own place, bookmarks and rating, and never borrows another copy's `pair`.

- `GET /v1/authors/{id}` accepts a contributor ID. It returns `id`, `name`, `libraryId`, `description` and `portrait` as strings. Use the authenticated portrait path when present. Authors outside the current grants return 404.
- `GET /v1/activity` returns `jobs` in website order, up to 80. Each entry has `id`, audio `item`, optional companion `ebook` (empty for conversions), `kind` (align, m4b, mp3 or opus), `state`, integer percent `progress`, `updated` in Unix milliseconds and boolean `expired`. States include requested, queued, running, paused, stopping, canceled, failed, expired and complete. Alignment jobs include a per-reader `revision` and optional `cause`. A mismatch appears as failed with `cause: "mismatch"`. Match the job ID and revision to the current edition before showing controls or sending changes. If an older server omits the revision, fetch the item and use its current analysis revision. Refresh Activity separately from catalog deltas.

Both endpoints require a normal session. Older servers return 404.

## Native management

Check `nativeManage` on sign-in, activation, refresh, account or catalog responses. It means the device supports the following requests. Each operation also requires the appropriate account permission. Preview and listener sessions cannot use them. Older unmarked native sessions need a fresh sign-in.

Send `POST /v1/manage` with JSON up to 512 KiB. Start with just the area and any required target, for example `{"area":"convert","id":"audio-item-id"}`. IDs refer to editions, except for portraits which use an author ID. Omit the ID for untargeted areas.

| Area | Target | Supported actions |
| --- | --- | --- |
| settings | | preferences, revoke |
| admin | | general, library, private-libraries, scan, analysis, conversion, permissions, default-theme, remove-theme, create-user, edit-user, disable-user, enable-user, reset-password, revoke-user |
| add-reader | | invite |
| themes | | search, preview, install, remove |
| edit | Edition | search, match, save, restore |
| covers, portraits | Edition or author | search, save, restore |
| convert | Audiobook | start, discard |
| epub | | search, preview, read, add, discard |
| activity | | pause, resume, cancel, discard, retry-waveforms |

A query or preview returns `changed: false`, a title, an optional opaque string revision, and sections. Each section has a title, optional detail and actions. Render the text using native controls. Treat all labels and values as plain text. Ignore unknown actions and disable an action if it requires an unsupported field.

1. For each action, show its label, optional detail and fields. Each field has a key, label and kind. Initialize from `value` or the empty string. Support text, multiline, number, password, toggle (1 or 0), choice and multi (comma-separated IDs). Choices have a value and label. Keep passwords out of saved drafts and logs.
2. Honor `required`, `destructive` and `confirmation`. Copy the action's fixed `values`, including any target revision. Merge the edited field values as strings. Return the original area, target, response revision if present, `action` set to the action ID, and the merged `values`.
3. Follow intermediate responses until the user confirms a change. A committed operation returns `changed: true`, a message and an empty sections array. Refresh affected data. After a lost response, check current state before submitting another write.
4. Manage and preview errors include a numeric `code` and a `message` when available. Handle HTTP 409 by reloading the target for review. HTTP 410 means the preview expired.

### Artwork, themes and converted files

For negotiated clients, the admin action `private-libraries` accepts the returned `policyRevision`, `enabled` (0 off, 1 on, 2 paused), `destination` (shared or private) and `quota` (blank or a size such as `2 GB`). Use the offered states. After activation only 1 and 2 are valid. The permission keys `private_upload`, `upload` and `manage_shared` are independent. An account quota may be blank to inherit or `unlimited` to override the default.

For metadata changes include the edition's `audienceRevision`. For join, separate and analysis send that field plus `otherAudienceRevision` for the other edition. Use the companion in the current pair for analysis. Even if the job and pair revisions are unchanged, either audience can have changed since the last read. On a conflict refresh both editions and review again. For cover or portrait file previews pass the current management panel's opaque revision as `X-Pagehound-Revision`.

For local previews, send multipart POST to `/v1/preview/covers/{id}`, `/v1/preview/portraits/{id}` or `/v1/preview/themes`. Send the named file first under `file` (8 MiB maximum, 9 MiB total request). For a theme, require the user to confirm permission to install it, then include `licensed=on` after the file.

The response has the same shape as a management query. An action's `image` identifies a private JPEG at `GET /v1/art/image/{nonce}`. Theme previews provide six RGB colors, in background, text and accent order for light and then dark. Submit the resulting action through `/v1/manage` only after review.

Ready audio copies appear in Activity and Convert. Use the section's `output` ID with `GET /v1/output/{job}`. Both download and conversion permissions are required. The file supports byte ranges. Format `m4b` is a single audiobook. Formats `mp3` and `opus` are chapter ZIP files.

### Uploading books

1. Send `POST /v1/uploads` with a manifest such as `{"library":"id","files":[{"name":"Example.epub","size":12345}]}` (512 KiB maximum). The reply contains the draft `id`. Upload a single EPUB (up to 128 MiB), M4B, M4A or MP3, or up to 512 MP3 tracks. The total limit is 8 GiB.
2. In manifest order, POST the raw bytes to `/v1/uploads/{id}/chunk/{offset}`. The offset starts at zero and counts bytes across all files. Each chunk is exactly 8 MiB or the remaining bytes of the current file, whichever is smaller. Wait for HTTP 204 before advancing.
3. POST to `/v1/uploads/{id}/check` and show the returned files, title and author. For a legacy shared-only upload, confirm those fields and send the edited title, author and returned `restoring` boolean to `/v1/uploads/{id}/publish`. For a negotiated session use the review below, including before activation.
4. POST to `/v1/uploads/{id}/cancel` to discard an unfinished draft. It is tied to this login, survives token rotation and expires after 30 minutes idle. A server restart drops unfinished drafts. If the final response was lost, first resolve the original operation.

#### Review a destination

Send the edited metadata and chosen destination to `POST /v1/uploads/{id}/review`. Review again on a destination or metadata change. No new transfer is needed.

```json
{"library":"p9","title":"River","author":"Mara Moss","restoring":false}
```

An example response for a complementary audiobook follows. The reverse direction uses `kind: "epub"`.

```json
{
  "decisionId":"review-id","library":"p9","title":"River","author":"Mara Moss",
  "restoring":false,"existing":null,"analysis":true,"files":["River.epub"],
  "destination":{"id":"p9","name":"Private","visibility":"private"},
  "match":{"item":"a7","library":"s1","name":"Household","kind":"audio",
           "title":"River","author":"Mara Moss","duplicate":false}
}
```

Show `destination` and `files` from this review. Only show a promise of automatic Read Along analysis when `analysis` is true. A readable shared duplicate does not require contribution permission to open. A complementary suggestion requires it.

If `existing` names an exact edition at the destination, offer to open it and cancel the draft. If `restoring` changes, show the server's restored metadata and require confirmation again. Otherwise show the reviewed destination. For a private upload with a match, focus **Keep private** and offer **Share with Household** or, for `duplicate: true`, **Open shared edition**. Back returns to review. No match is a normal result.

POST the reviewed values to `/v1/uploads/{id}/publish`. Keep the original reviewed library ID even when sharing with the suggested library. Use `keep_private` for Private, `publish` for a direct shared upload, `share` for the offered complement or `open_shared` for an offered duplicate. Only an explicit action may change the audience. The reply is `{"item":"edition-id"}`.

```json
{"decisionId":"review-id","operationId":"9d3b240a-1549-412e-9df2-a5d3e027f802","library":"p9","action":"keep_private","title":"River","author":"Mara Moss","restoring":false}
```

#### Share, move, withdraw or delete

Use an activated login online. `GET /v1/sharing/{item}` returns an `actions` array. Show only those actions. Mounted originals have no sharing actions. Request a preview with `POST /v1/sharing/preview` and one of these JSON bodies.

```json
{"action":"share","item":"e2","library":"s1"}
```

For sharing, replace `item` with `items` (an array of edition IDs) or `series` (a series ID) to review a selection. For `move_back`, `withdraw` and `delete_private`, send just `action` and `item`. A move back may be blocked by quota or an existing edition. Offer withdrawal separately if allowed.

The preview includes `decisionId`, `action`, `library`, `name`, `message`, `canConfirm` and `editions`. Show the affected audience, consequences and reviewed editions including title, author, kind, bytes, metadata and authenticated `cover`. A shared preview uses original artwork. Only `ready` editions move. For `duplicate` offer to open `existing`. A `missing` edition needs a separate restore. Do not include companions implicitly. Series decisions cover only the reviewed selection.

If `canConfirm` and the reader confirms, echo the returned library and action to `POST /v1/sharing/confirm` within 15 minutes.

```json
{"decisionId":"sharing-review-id","operationId":"cc47686b-0067-4d7a-add6-02d79202e96c","action":"share","library":"s1"}
```

Refresh the catalog on success. The result contains `action`, `library`, `items` (changed IDs) and `skipped` (unchanged IDs).

For both publication and sharing, persist the exact confirmed request with a fresh UUID per operation before sending. If the outcome is unknown, retry that identical request under the same account and server generation. Never substitute another destination, action or operation ID. A completed receipt can survive a new login with the same access. An unused decision belongs only to the original login. Refresh options on 403, check availability on 404, review again on 409 or 410 and check storage limits on 413. HTTP 426 requires a compatible client.

## Browser tools for older clients

The `tools` flag means this sign-in supports an isolated browser. It grants no additional permissions. Newly signed-in Pagehound clients and activated previews are eligible. Existing logins from older servers need a fresh sign-in for this feature. Rotation preserves eligibility. Listener and preview sessions cannot open tools. Keep any pending edits when renewing a sign-in.

1. After the user chooses a tool, finish saving progress and pause playback. Send `POST /v1/tools` with an empty JSON object and normal bearer authentication. Keep the returned `id` and one-use `ticket` only in memory. A new grant replaces the previous one for that device.
2. Use a fresh private browser limited to the configured HTTPS origin. Provide the ticket as the `__Host-pagehound-open` cookie on the first top-level GET to `/web/tools` within 30 seconds. Use Path=/, Secure, HttpOnly, SameSite=Lax, no Domain or expiry. Never include credentials in a URL or log. Never give the browser a bearer token. This direct navigation must have no Origin, Referer or existing account cookie.
3. The optional `target` query parameter is a percent-encoded local path. The default is `/settings`. Other choices are `/admin`, `/add-reader`, `/upload`, `/epub`, `/themes`, `/activity`, `/activity?job={id}`, `/book/{id}`, `/covers/{id}`, `/portraits/{id}`, `/edit/{id}` and `/convert/{id}`. Use the advertised permissions. The destination checks access again.
4. The 303 clears the ticket and sets an independent session cookie. Follow only in the private browser, never forwarding custom headers. Allow user-selected uploads. Block external navigation, login changes, player and download routes. Close the view on sign-in prompts. Use the regular website for saving files.
5. On exit, discard the browser and its data. Send `POST /v1/tools/close` with the original `id` in a JSON object using the native bearer. Refresh the library and account preferences before resuming. Closing an old grant cannot end a newer one.

The tool closes after about 30 minutes of inactivity or 12 hours total, or sooner if the parent login ends. Authenticated foreground polls and upload chunks count as activity. The app and tool count as one device when signing out other sessions.

## Sending changes

Send one operation at a time to `POST /v1/change`. The operation ID is a new UUID. Persist the full payload before sending it. If the response is lost, replay the same operation with the same ID. Pagehound commits a successful write and its receipt together. Reusing a successful ID with a different payload returns HTTP 409.

```json
{
  "id": "c19efb78-bc59-4625-9cfa-6d85178d7964",
  "kind": "rating",
  "item": "edition-id",
  "generation": "edition-generation",
  "base": 2,
  "stars": 5,
  "pairRevision": 1,
  "otherGeneration": "companion-generation",
  "otherBase": 3
}
```

When the account response has `bookmarkNotes: true`, use `bookmarkNote`, `removeBookmark` and `restoreBookmark` to preserve each bookmark’s ID, position and anchor. Replaying a removal returns the original deadline. After expiry, cleanup may advance the revision again. Fetch the current bookmarks on conflict. The legacy `unbookmark` permanently deletes a bookmark.

Use the current edition generation for all edition writes. Include the companion generation on paired edits. Use the resource's own revision as `base`, including zero when it is absent. A successful receipt includes `revision` and, when applicable, `otherRevision`. Apply a receipt only to a later change based on the version it consumed. HTTP 401 requires renewed credentials. HTTP 403 indicates a permission denial, 404 an inaccessible target and 409 a stale or conflicting edit. Refresh and let the reader choose before issuing a replacement operation.

| Kind | Base | Fields |
| --- | --- | --- |
| rating | ratingRevision | stars from 1 to 5, or 0 to clear. Include pairRevision. For a pair, include the companion rating revision as otherBase. |
| bookmark | bookmarksRevision | seconds for audio or spine and paragraph for EPUB, optional anchor and label. The operation UUID is the bookmark ID. |
| unbookmark | bookmarksRevision | bookmark ID in bookmark |
| bookmarkNote | bookmarksRevision | bookmark ID in bookmark and label (up to 300 UTF-8 bytes, empty clears it) |
| removeBookmark | bookmarksRevision | bookmark ID in bookmark. Returns undoUntil in Unix milliseconds. |
| restoreBookmark | bookmarksRevision | bookmark ID in bookmark, using the removal receipt's revision within 60 seconds |
| metadata | metadataRevision | title, author, description, genres, series and number. Requires edit permission. |
| collection | collection revision | item is the collection ID, a fresh UUID on create. Send action create, rename, add, remove or delete. Include name or member as appropriate. Use the instance generation as a decimal string. Shared collections are read-only. |
| join, separate | pairRevision | other is the companion ID, otherBase its pair revision. Readers can change their personal matches. Changing the shared match requires management permission. |
| analysis | analysis.revision | action start, pause, resume, retry, cancel, again or approve. Include pairRevision and the current job ID in job when present. The receipt includes job. |
| follow | followRevision | mode ask, apart or together and pairRevision. Standalone editions support apart and ask. |
| finishPreference | finishRevision | item is the authenticated user ID. Send markRead as a boolean. |
| progress | place.revision | Manual status or reset. Send action, both and pairRevision. Include otherGeneration and otherBase when paired. |
| place | place.revision | Direct coordinates and finished. For a pair include pairRevision, otherBase for the companion place, mapId and followRevision. |
| resolve | place.revision | held is the candidate ID. Send heldRevision from the candidate and choice keep or accept. |
| import | place.revision | Direct coordinates and pairRevision. See migration below. |

When the catalog shows no companion, omit `otherBase`, `otherGeneration` and pair consent from a new place or rating. A zero revision still identifies a paired write. This distinction lets readers save progress while another edition is temporarily unavailable. Keep any older paired operation intact for review if the pair changes.

Use `progress` only when the current editions advertise `progressActionsV1: true`. The account and catalog advertise the same capability. Check again before replaying offline edits. Pause the affected player and save pending changes before capturing revisions. Send `finish` or `unfinished` to change status without moving the saved page or playback time. Send `reset` to clear a confirmed place and keep bookmarks. A boolean `both` is required. Set it to true only for an explicit choice of both paired editions. The response includes the updated place and any changed companion place. A finished ebook with `place.manual` reopens at its saved anchor. Playback at a natural end restarts from the beginning.

Deploy the server first. Older clients can still send `place` actions that finish or reset both editions and may restart a manually finished ebook. Never translate a queued single-edition change into a legacy paired action. Keep incompatible edits for review.

For requested, queued, running or paused jobs, `analysis.canCancel` on an edition tells the reader whether cancellation is available. Only the requester or an authorized analysis manager can cancel a visible job. A false value overrides role defaults. When absent, offer cancellation only to managers with analysis permission. A request awaiting approval uses **Cancel request**. After approval use **Cancel analysis**.

Use zero-based reading order, excluding non-linear EPUB entries. An anchor may contain the generation, a version 1 global word, a bounded Readium locator, chapter fraction and context. A web place outside the linear spine has a null spine and needs review. Audio uses absolute seconds. If a track is supplied, its zero-based index, digest and offset must agree with the timestamp. Anchors have a 16 KiB limit.

An unresolved listening session has a stable candidate ID and a separate revision. A later observation from that session can be a rewind. Fetch `/v1/changes` even if the saved place did not change. A stale candidate or saved place rejects both choices with HTTP 409.

A direct move may update the companion once. Every `place` receipt includes the saved `place` and the catalog’s `tied` flag at commit time. Explicit consent can establish a tie even when neither place changes. The server includes `otherPlace` and `otherRevision` only when the companion moves. Send `consent: true` only for an explicit **Ask me** decision or a reader choosing which place to use after **Keep together** diverges. Send the chosen current coordinates even if unchanged. The server checks consent against both revisions, the pair, preference, map and active holds. While the device verifies a new map, send an empty `mapId` without consent to save only the direct move. A stale nonempty map ID or consent without the current map returns HTTP 409. Unmatched passages leave the other place alone. Automatic seeks require a recording longer than 15 seconds and at least 15 seconds remaining. Explicit `action: "finish"` and `action: "reset"` apply to both formats. Use `action: "undo"` with earlier direct coordinates to undo an explicit mark. The server can undo the companion mark if neither place has moved.

### Returning after a follow

An edition’s nullable `previous` contains the first direct place displaced by a native, browser or listener move. Later follows keep it, including when a natural completion finishes the other format. An untouched starting place is offered only after completion. Turning a page yourself supersedes the ebook’s note. A recording keeps its note while you listen. An explicit mark clears both notes.

The object contains the original `place`, the matching `otherPlace` from the old tie when available, and `tied`. Both places use the same shape as catalog positions. A `place` change receipt returns `previous` for the target edition and `otherPrevious` for its companion. A null value clears that edition’s note.

To return, target the edition that has the note. Send `kind: "place"`, `action: "restore"` and `previousRevision` from `previous.place.revision`, including zero. Supply the displayed `base`, `otherBase`, both generations, `pairRevision`, `followRevision` and `mapId`. Stale revisions, a missing note, an unresolved hold or a stale nonempty map ID return HTTP 409.

Pagehound uses its saved positions even if the request includes coordinates for a local preview. It restores the companion only when the note includes `otherPlace`, saving any displaced position in turn. Restoring creates no playback history. The places are tied again only if the old tie, current map and requested map all agree and the follow setting allows it.

## Importing an old device

An alias can narrow the candidates. New Audiobookshelf catalog imports retain the source item ID. Older imports may have no alias. Check all track hashes, sizes and order. The server indexes EPUB `textProfile` in the background for matching rewritten copies. A profile is optional and does not authorize using a different file for a map.

Send independent `import` operations for verified places. These skip listening history and automatic following. For a paired migration use `hold: true` on the first write and `hold: false` on the second. The first receipt and both editions in the owner's catalog expose `migrationHold: {id, first}`, the first operation ID and the edition it changed. Send that ID in `holdId` on the second write. A rejected second write leaves the hold in place. After discarding a local import, refresh both places and send `action: "release"` with `holdId` from either edition to retain both current server places. A late second write cannot complete an abandoned hold. To replace a reviewed place, use `action: "replace"` with `confirmed: true`. Include the current base and, for a pair, both generations, pairRevision and otherBase.

## Tracking Read Along analysis

The paired editions share an `analysis` object for the latest job. Its `id` identifies the attempt, and `revision` protects job controls. A checkpoint update can change the catalog snapshot without invalidating those controls. In this example, speech recognition stopped at 19% after 42 completed windows.

```json
{
  "id": "job-id",
  "state": "failed",
  "revision": 4,
  "progress": 19,
  "checkpoint": { "cursor": 42, "progress": 19 },
  "cause": "inference",
  "note": "Speech recognition stopped. Retry to continue from the last saved passage."
}
```

The cursor counts completed audio windows, including skipped passages. Zero means no window has completed. The checkpoint percentage matches `progress` and survives failure. A retry continues the same job at the next window. Isolated invalid timestamps produce no guessed anchors. The normal coverage checks still apply.

Use `cause` for decisions. The optional explanation in `note` contains only known server messages. A null cause means there is no specific issue. An older server may omit both `cause` and `checkpoint`.

| State | Cause | Next step |
| --- | --- | --- |
| queued | gpu_memory | Wait for available GPU memory. The server checks automatically. |
| failed | model_start | Retry after the server can load the speech model. |
| failed | gpu_start | Retry after the server can start the GPU. |
| failed | inference | Retry from the saved passage after speech recognition stopped. |
| failed | storage | Retry after freeing server storage. |
| failed | processing | Retry after checking the source files. |
| failed | mismatch | Too few passages matched. Use `again` for a fresh analysis. |

A failed replacement leaves the previous compatible map available. The `again` action creates a new job from the beginning.

## Drawing a waveform

The server measures the loudness of every audiobook in the background, including recordings without an ebook. An audio edition's `waveform` is null until that finishes, then holds an authenticated path such as `/v1/waveforms/{id}`. The change arrives as an ordinary catalog delta. Ebooks always have null. Older servers omit the field. Show a plain seek bar in all of these cases, never an invented shape. Recordings of 100 hours or longer stay null.

When an app first adds waveform support, discard its saved `snapshot` once and fetch the full catalog. Waveforms that finished before that update are not repeated in later deltas.

`GET /v1/waveforms/{id}` needs a normal session and access to the edition. Download permission is not required. It returns 404 when there is no waveform.

```json
{
  "version": 1,
  "item": "edition-id",
  "generation": "edition-generation",
  "seconds": 36000.0,
  "bucketMs": 500,
  "floorDb": -60.0,
  "count": 72000,
  "levels": "base64"
}
```

- `levels` is standard padded base64 of `count` bytes. Byte `i` covers the half-open interval from `i * bucketMs` to `(i + 1) * bucketMs` on the same absolute timeline as `place.seconds`, chapters and track offsets. The last bucket can extend past `seconds`.
- A level is the RMS loudness of the mono mix on a linear decibel scale. 255 is full scale and 0 is `floorDb` or quieter. Convert with `floorDb * (1 - level / 255)`.
- Ten hours take 72 kB before base64. Within the account's storage, cache the response by `generation`. The same generation and version always has the same levels. Reject an unknown version, a different generation or a `count` that is zero or does not match the decoded length, and fall back to a plain seek bar.

Use this reduction so a book has the same shape in every app. It works for the whole recording, a chapter or a zoomed window. For a window from `start` to `end` seconds, first take the levels from `floor(start * 1000 / bucketMs)` up to but excluding `ceil(end * 1000 / bucketMs)`, limited to `count`. An empty window has no bars.

1. For `n` bars over `m` levels, bar `i` (from 0 to `n - 1`) is the arithmetic mean of levels from `floor(i * m / n)` up to but excluding `floor((i + 1) * m / n)`. If that range is empty, use the single level at its start. Do not use the maximum. Narration peaks are nearly constant, so the result would be a solid block.
2. Let `high` be the largest mean. Sort the means in ascending order and take the one at index `floor(n / 20)`. Let `low` be the smaller of that value and `high - 25.5`, which is 6 dB.
3. The height is `0.2 + 0.8 * clamp((mean - low) / (high - low), 0, 1)`. If `high` is 0 the selection is silent and every height is 0.

In the player, mark chapter starts with small round dots, 3 points wide, in a strip of 8 points above the bars. The bars keep their full height below it. Leave out a chapter at 0, a dot less than 8 points after the previous one and one within 3 points of the end. This thins only the dots, never the chapter list. Mini-players and cards have no dots.

Save waveforms on disk so they appear without a connection and after a restart. Save each one that is shown, and fetch them in the background for downloaded audiobooks and books in progress. This includes accounts that can only stream. Remove them on sign-out, on an account switch and when the generation changes. Check a saved file the same way as a response.

With levels `[90, 90, 180, 180]`, four bars are `[0.2, 0.2, 1, 1]`. A waveform is only a picture. Never use it to infer chapters, silence to skip or a place in the text.

### Waveform progress

`GET /v1/activity` also returns `waveforms`, the background pass as this account sees it. Older servers omit it. Show no waveform status then.

```json
{
  "ready": 13, "total": 47, "waiting": 33, "current": "audio-item-1",
  "secondsLeft": 1140, "resting": false,
  "failed": [{"item": "audio-item-2", "retryAt": 1798740000000}],
  "retrying": ["audio-item-3"], "unavailable": ["audio-item-4"]
}
```

- `total` is `ready`, `waiting` and `failed` together. It counts only audiobooks this account can open. `waiting` includes `current`, the recording being measured now. `current` is null between recordings and while the server works on a book this account cannot open.
- `secondsLeft` is an integer estimate for the waiting recordings, not for failed ones. It is null when nothing is waiting, while `resting` is true and before the server knows its speed. Books that this account cannot open can delay it.
- `resting` means that recordings are waiting for the administrator's analysis hours. Do not poll while it is true and `current` is null.
- `failed` recordings could not be read. From `retryAt`, in Unix milliseconds, the server may try again. Its queue and the analysis hours can delay the attempt.
- `retrying` lists waiting recordings that someone asked to try again.
- `unavailable` recordings are too long for a waveform. They are not failures, and there is nothing to do about them.
- Work out one book's state in this order: Ready when the edition has a `waveform`, Not available (`unavailable`), Drawing now (`current`), Needs attention (`failed`), otherwise Waiting to start.

**In Activity,** show each book once. Group `jobs` by `item`, so its Read Along analysis, conversions and waveform share one title. Sections from `/v1/manage` are one per job and carry the same `item`. Put the whole library in a summary without titles, such as "13 of 47 ready", then "33 left to draw, about 19 min" and "1 needs attention". The estimate belongs to what is left to draw. When everything is done, say "All 47 ready".

Order books by waveform news first: `current`, `failed`, `retrying`, then the usual order of jobs. This applies to books that already have jobs too, and within such a book the waveform comes first. When a listed book's waveform is ready, one quiet line such as "Waveform ready" is enough. List a book without jobs only for one of those three reasons. With more than three `failed`, show one entry for all of them, such as "12 books couldn't be read", with one retry. The shared entry then stands in for `failed` in the order. A failed book that also has jobs keeps its own entry in its usual place among the jobs, marked Needs attention, so that many failures cannot push running work down. Do not repeat its title or its retry in the shared one. With more than three `retrying`, leave them to the count. Never say that there is no activity while `waiting` is above zero.

**In the player,** put a short reason under an even line: "Drawing this book's waveform now.", "Waveform waiting its turn.", "Waveform waiting for your server's analysis hours.", "Couldn't draw this book's waveform." or "This recording is too long for a waveform." Link to Activity except in the last case. Draw a waveform that finishes while the player is open, including in a mini-player. Poll only while the screen is visible, every 5 to 10 seconds. A refresh must not move focus or interrupt a screen reader when nothing changed.

With analysis permission, `POST /v1/manage` with `{"area":"activity","action":"retry-waveforms"}` puts all failed recordings next in line. Add `"values": {"item": "audio-item-id"}` to try one book, and use that for a button that belongs to one book. An item this account cannot open returns 404. They still wait for the recording in progress and for the analysis hours, so label the buttons "Try again" and "Try all again", never "now". The Activity panel from `/v1/manage` does not offer this action, because earlier apps reject a panel with an action they do not know. Offer it from `failed` and the `analyze` permission.

## Installing Read Along results

A completed job can have paragraph cues only. Request re-analysis to create a word map. A prior usable map remains available during re-analysis. `GET /v1/maps/{mapId}` requires current download permission and access to both editions. Validate the ID, version, edition IDs and generations, ordered tracks, spine hashes and word bounds before switching maps. The maximum response is 32 MiB.

Each spine record contains a word count and the SHA-256 of version 1 words separated by one ASCII space, without a trailing space. The shared test vector `Café’s ONE 42`, `二`, `after` normalizes to `cafe's one 42 after`. Anchors are arrays of milliseconds, global word, spine and paragraph. Gaps are half-open millisecond intervals. Neither device should infer a position inside a gap. Installing a map never moves progress.
