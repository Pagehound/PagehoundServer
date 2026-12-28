# The Pagehound web library

The web app is a full client of the [same library](PLAN.md). A reader can pick up the story, organize a collection and finish a book entirely in the browser. An operator can inspect an import or repair a pairing without interrupting playback. Ship the web app in the same container as the server.

## A place to come back to

Open directly to **Continue**. Give the last active book its original cover, title, author, current chapter and one unambiguous action, **Resume reading** or **Resume listening**. Show the other format beside it only when available. If an offline phone and a reader disagree, show both chapter names and their timestamps and let the reader choose. Keep the rest of the shelf visible.

Use the proportions and color of the books themselves to set the tone. A small original foxhound following an open page forms the library mark. Keep the mark out of the reading surface. A wide feature shows the actual cover against a quiet field sampled from the jacket, with a sharp type column alongside. Avoid blown-up duplicate art. A missing cover gets a locally drawn title page with author, series number and a recognizable spine. Display square audiobook art and portrait covers without cropping.

- Use ink `#141E2B`, paper `#F9FAF7`, blue `#164A89`, pale blue `#DBEAF8` and dark canvas `#111821`. Reserve blue for the active passage, focus and primary action. Enforce foreground contrast against variable cover colors. Support light, dark, system and high contrast.
- Use locally packaged Source Serif 4 for titles and the initial reading face, and a system sans for controls and navigation. Retain the chosen face's redistribution notices. Use tabular numbers for elapsed time and no moving ornament. Make controls legible over long translated titles and large type.
- Left-align the catalog. Give covers the visual weight. Keep titles and authors as real text. At desktop size use a narrow library rail, a flexible shelf, search at the top and an optional bottom player. Keep management under **Library settings** for permitted users. On phones show the last book first, a two-column shelf where it fits, and a mini-player above safe-area navigation. Reserve space so it covers no book or control.

### The first screen at two sizes

```text
Desktop
Pagehound       Search title, author, narrator or series            Account

Continue        [           ]   The Lantern Keeper
Library         [  jacket   ]   June Arden
Series          [           ]   Chapter 8, The Crossing
Collections     [           ]   [Resume reading]  [Listen from here]

                Next in your series                          See all
                [cover]    [cover]    [cover]    [cover]    [cover]
                ...

When playing    The Lantern Keeper     Back 15    Pause    Ahead 15     1.25×

Phone
Pagehound                                  Search
[cover]  The Lantern Keeper
         Chapter 8, The Crossing
         [Resume reading]  [Listen]
Next in your series
[cover]                  [cover]
...
The Lantern Keeper                        Pause
Continue       Library       Collections
```

The titles and progress are synthetic examples. Show only meaningful sections. A reader without a place sees the library. An empty library gives an operator **Add a folder** or **Import library**. Other users get a plain explanation if nothing has been shared. A failed scan keeps the last shelf visible with a retry. Restore position, filters, sort and keyboard focus on Back.

## Browse and own the collection

- Search title, author, narrator, series and collection with partial matches and spelling tolerance. Filter by format, language, progress, genre, availability and read-along readiness. Offer cover and compact list views, sort, a clear filter reset, paginated deep links and shareable item URLs that recheck permissions.
- Give authors, narrators and series dedicated pages. Show series in reading order, including fractional volumes. Keep related editions on the work page, with narrator, runtime, sample, chapters, release year and description. Preserve distinct editions and make the selected pair visible. Only offer **Listen from here** for a safe match. A sample never moves the saved place.
- Create, reorder, rename and share collections with clear ownership. Let readers bookmark a paragraph or time with a private label and return to it. Manage finished and unread state with an undo path. Explain effects on both formats before an explicit reset. Keep destructive controls out of the transport bar.

## Read, listen or do both

**Read.** Open a quiet, centered text column with configurable font, size, line spacing, margins, theme and page or continuous flow. Provide contents, in-book search, bookmark navigation, keyboard paging and visible touch controls. Save a durable text locator and word anchor. Reflow after a resize or font change preserves the passage. An inaccessible book offers a specific recovery action.

**Listen.** Keep a single player alive as people browse. Expand into cover, chapter title, elapsed and remaining time, seekable chapter timeline, chapter list, adjustable speed, short skips, bookmarks, timer and a switch back to reading. Streaming, buffering, paused, interrupted and reconnecting are distinct states. Restore the last confirmed position after a failed seek. Renew access without restarting a book. Support keyboard operation and [media keys where available](https://developer.mozilla.org/en-US/docs/Web/API/Media_Session_API). Never autoplay on sign-in.

**Read along.** Place text and transport in the same view. Emphasize the current paragraph with a restrained margin line and optional background. Advance only on supported markers. During music, omitted lines or uncertain passages hold position. Scrolling away suspends automatic following and exposes **Return to narration**. Selecting a passage offers **Listen from here** when verified. Do not let a glance ahead, a sample or a programmatic scroll become an independent progress edit. Support reduced motion and disable automatic scrolling on request.

**Switch devices.** Send explicit place events during use and on pause or visibility change. Keep a small durable outbox for confirmed actions during connectivity loss. Show unsent status and reconcile when online. Do not rely solely on a browser close callback. Use the same conflict, finish and undo rules as the API. Test with two tabs and a phone. Offer permitted original-file downloads. Full browser-offline playback and installable app support can follow.

## Manage the server

- After local account bootstrap, guide an operator through configured media roots, import preview, user access and the first scan. The browser selects only allowlisted roots. Respect filesystem permissions. Do not offer arbitrary host file browsing.
- Show ready, unmatched, incomplete, duplicate and inaccessible media with concrete reasons. Compare two editions by cover, author, narrator, runtime and track count. Preview a pairing before saving. A manual override never bypasses proof. Preserve decisions across scans. Preview affected users and distinguish removal from the catalog from deletion of an original.
- Give operators a job queue showing book, current stage, processed/total windows, actual CPU or NVIDIA device, reason for fallback and retry information. Pause, resume, reprioritize or cancel with an explicit shared-job warning. Reader controls change only that reader's demand. Failed imports and low space have recovery steps. Show operating version, compatibility, backups and last successful scan. Keep personal positions and titles out of diagnostics.
- Library editing includes covers, title, contributors, genres, series name and number. Validate edits and conflicts. Separate personal fields from shared ones. Support library grants, roles, device revocation and audit history without showing credentials.

## Implementation and acceptance

Render semantic HTML in Rust. Serve styles, fonts, icons and compiled Rust WebAssembly locally, with only [generated browser bindings](https://wasm-bindgen.github.io/wasm-bindgen/examples/without-a-bundler.html) for module loading and DOM access. No handwritten JavaScript application, Node service or interpreter-based build scripts. Standard links, forms, search and native audio controls should work before enhancements load. Keep one audio element mounted. WebAssembly intercepts ordinary in-app navigation, swaps only the main region and restores history, title and focus. Ordinary links still work as full navigations without enhancement. Prefer direct, sequential MP3 and AAC-in-MP4 ranges with tested MIME and codec support. Supply a server-transcoded browser-playable stream for unsupported codecs. No mandatory HLS script. A same-origin media route checks the active browser session on each range. On expiry renew once, reopen at the last confirmed offset and prompt for sign-in if refused. Never put credentials in audio links. Stream short-lived stage changes with resumable events and ordinary snapshot recovery.

Use a protected same-origin browser session with Secure, HttpOnly, SameSite cookies, CSRF tokens and origin checks. Never expose the session to the book. Parse untrusted EPUBs into a sanitized, versioned document model. Render text and an allowlist of inert formatting and local resources. Drop scripts, forms, event handlers, remote requests, arbitrary CSS and active SVG. Emit canonical spine and word anchors from the server before sanitization, including for books without narration. Retain the mapping across layout and never recount words from rendered HTML. Serve only validated, size-limited raster book images inline. Reject inline HTML, SVG and book fonts. Use explicit MIME types, nosniff, an attachment disposition for original documents, and a content security policy without inline scripts. Preserve only approved formatting properties. Block external book resources by default. Apply resource limits, a restrictive content policy and isolation from privileged UI. Test with hostile markup and no unexpected network traffic. Do not cache private pages or media across accounts.

**Before release**, inspect the real interface at 1440 and 375 CSS pixels, tablet, landscape and 200% zoom. Test recent Safari on iPhone and macOS, Chrome on desktop and Android, and Firefox desktop. Record exact versions. Verify keyboard-only and screen-reader use, visible focus, descriptive controls, 44 px touch targets and [WCAG 2.2 AA](https://www.w3.org/TR/WCAG22/) contrast. Include empty, loading, long titles, missing art, errors, access loss, paused and running analysis. Check a large seeded library with bounded page sizes, responsive images and lazy loading.

A passing walkthrough starts a book on the web, continues in Prologue, resumes at the right paragraph in the browser and plays while editing a collection. Another covers a cold import, ambiguous narration, completed analysis, turn across a skipped passage, lost network, concurrent edits and recovery. At stage 3 verify the same anchor after font, orientation and viewport changes in every engine. Fall back to continuous flow where pagination cannot preserve it. Verify page restoration after import with the native reader. Require visual review of home, catalog, details, text, player, read-along and management on desktop and phone before implementation sign-off.
