# Architecture

## Persistent Deep Scan workspace

`src/inventory/` owns full-depth metadata traversal, SQLite persistence, registry ownership correlation, investigation classifications, and duplicate analysis. It has no Slint dependency. `src/app/inventory.rs` converts paged query results to Slint models and coordinates scan cancellation, live counters, Explorer actions and the manual file cart. `ui/pages/inventory.slint` contains the workspace controls and shares the existing window's theme and treemap.

The walker opens children relative to a validated directory handle and refuses reparse traversal. Windows returns native UTF-16 names, logical lengths, allocation sizes, attributes, timestamps and, where supported, file references together in directory records. ByteBroom groups volumes by Windows disk number and runs up to four readers. Roots on the same disk share a reader unless Windows confirms that the disk has no seek penalty and there is more than one root. In that case the disk can use two readers. Volumes with an unknown or multi-extent mapping run in a separate serial pass. Readers send batches of up to 128 events through an eight-batch queue. One SQLite writer folds each stream's directory totals into its parents and commits after about 8,192 entries or 200 ms, checked between batches. Open directories accumulate totals on a stack and close once. Direct child IDs replace repeated project marker searches. A compact temporary identity table deduplicates hard links across reader streams. A persistent directory queue records transient-file totals for subsequent analysis in pages of 512. Fast snapshots remain ineligible for indexed file cleanup until analyzed. A supported single-root Fast snapshot can be promoted using [USN validation](scan-performance.md). [Windows directory metadata](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/ab8e7558-899c-4be1-a7c5-3a9ae8ab76a0) · [Windows volume disk extents](https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-ioctl_volume_get_volume_disk_extents) · [Windows device seek penalty](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-device_seek_penalty_descriptor)

The database stores lossless native path BLOBs separately from searchable display text. Indexed child rows and bounded result pages keep the UI model independent of inventory size. A session-local SQL table assigns allocation to one encountered NTFS name per volume and file reference. Other filesystems contribute allocation when Windows identifies that they lack hard-link support. Unverified file allocation is reported separately by file count. Attribution describes the scanned namespace, and deleting an observed name can release fewer bytes. Alternate streams, filesystem metadata and shared block storage can affect comparisons with Windows-reported space. [Windows volume capabilities](https://learn.microsoft.com/en-us/windows/win32/fileio/obtaining-volume-information)

The scanner gathers machine and current-user uninstall records in both registry views. Contextual project markers and cache evidence contribute investigation classifications. Historical registry matches surface possible leftovers for review. Package ownership and future regeneration remain separate questions. Duplicate analysis is opt-in for an indexed folder. It groups eligible files by logical length, samples the beginning and end, then hashes the full unnamed stream for the remaining candidates. Content reads use pinned NTFS paths and verify metadata and single-link status before and after hashing.

One local process at a time owns inventory scan mutations through an exclusive lock file. SQLite WAL permits concurrent browsing of committed data. Cancelled, failed and interrupted sessions retain explicit statuses. A later scan marks abandoned sessions interrupted, then applies retention when it completes. Cleanup history has its own retention of 200 runs. The backend stores settings, exclusions and history locally.

The inventory file cart uses the existing handle-relative removal module. It takes only latest-snapshot single-file candidates of supported formats inside Windows personal folders. The preview verifies the current NTFS volume, file ID, timestamps, stream layout and access. The approved plan is consumed once. Execution checks the same pinned identities and attributes before requesting deletion. Verified duplicate groups stay outside automatic cleanup. System Storage uses a fixed Windows Settings URI so native Windows servicing handles system-managed cleanup. [Windows Settings URI](https://learn.microsoft.com/en-us/windows/uwp/launch-resume/launch-settings-app)

The focused project and developer-cache workflows described below retain their own scan policy and logical-size reports.

ByteBroom is a single Cargo package, `bytebroom`. It uses Slint at runtime, `slint-build` at compile time, and `windows-sys` for Windows volume metadata, scanning, and folder selection.

## Current structure

| Location                                        | Responsibility                                                                                       |
| ----------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `src/main.rs`                                   | Starts the app and returns startup errors. Windows release builds use the windowed subsystem.        |
| `src/app.rs`                                    | Starts Slint and coordinates drive refreshes and presentation.                                       |
| `src/storage/mod.rs`                            | Defines drive snapshots, capacity arithmetic, and formatting independently of Slint.                  |
| `src/storage/windows.rs`                        | Queries drive letters, types, labels, and capacity from Win32.                                       |
| `src/scanner/`                                 | Traverses Windows directories and returns plain Rust progress, statistics, and results.               |
| `src/global_caches/`                           | Resolves known developer storage, validates local paths, and schedules selected measurement roots.   |
| `src/analysis/`                                | Builds disjoint analysis views, bounded hierarchy snapshots, comparisons, and treemap geometry.      |
| `src/app/analyzer.rs`                           | Maps analysis snapshots to paginated Slint models and coalesces search and resize events.             |
| `src/cleanup/`                                 | Derives eligible candidates, enforces exclusions, and produces immutable read-only plans.            |
| `src/app/cleanup.rs`                            | Presents the Cleanup selection, validation progress, and preview in Slint.                           |
| `src/windows_desktop.rs`                       | Handles Explorer item IDs, native clipboard ownership, process tokens, and Windows UAC.              |
| `src/app/development.rs`                       | Presents the inventory, selection, filters, and paginated results in Slint.                          |
| `src/app/scan.rs` and `src/app/folder_picker.rs` | Coordinate one scan or folder picker at a time and present the results in Slint.                      |
| `build.rs`                                      | Compiles `ui/app-window.slint` with Slint's light Fluent style for standard widgets.                 |
| `ui/app-window.slint`                           | Owns the active page and the shared header.                                                          |
| `ui/components/`, `ui/pages/`, `ui/theme.slint` | Hold reusable controls, page layouts, and theme colors.                                              |

The desktop shell groups navigation by workflow and keeps the page title and available actions above the scrollable content. The shared palette, panels, and buttons distinguish primary, secondary, and destructive actions. Buttons support keyboard focus and Windows accessibility invocation. Standard Fluent controls handle text entry, filters, and checkboxes. [Fluent 2 layout](https://fluent2.microsoft.design/layout) and [Fluent 2 accessibility](https://fluent2.microsoft.design/accessibility)

A single background worker discovers drives on startup and on demand. It returns plain Rust data through Slint's weak-handle event-loop dispatch. Slint models are created and replaced on the UI thread. Refresh is disabled while discovery runs. When one drive is unavailable, the dashboard shows the remaining drives and reports the skipped letter.

The Windows adapter queries drive roots and suppresses Windows critical-error dialogs on the worker thread. It uses volume-wide capacity where available. Its fallback pairs the current user's total and free bytes so the figures remain consistent on quota-managed drives. The dashboard aggregates listed drive letters, so multiple letters that point to the same storage can count that capacity more than once.

The Slint window uses an inset navigation rail and a scrollable workspace. The dashboard draws its capacity gauge from the same aggregate used ratio as the capacity labels. Its scan panel opens the existing Deep Scan workspace or the project folder picker. Drive cards retain the drive-level analysis and Explorer actions.

## Read-only filesystem scanning

The scanner uses a depth-first stack of open directories with one fixed-size metadata buffer per active depth. It counts logical lengths from directory records and retains bounded directory summaries. The Windows adapter accepts direct local drive mappings and opens each child by name relative to a validated parent handle. It checks opened handles for reparse points, including the selected folder's ancestors. Unavailable child entries are recoverable, while failure to open or read the scan root ends the scan.

A background worker replaces a single progress snapshot at most about eight times per second. A Slint timer polls that snapshot through weak handles and joins the worker after it exits. Cancellation sets an atomic flag and asks Windows to cancel pending synchronous I/O. Providers that cannot interrupt a request can delay the final cancelled state. Closing the application during a scan requests cancellation and keeps the window responsive until the worker stops.

The native folder picker runs on a dedicated Windows STA thread and uses the selection-only tree style. The app retains the selected path in memory for the duration of the UI session.

A future CLI can call the same scanner without opening a window.

## Developer artifact detection

`src/detectors/` matches project and output markers against directory records. The scanner folds child sizes, counts, and access failures into the parent as each directory closes. Artifact measurement reuses those totals and issues no separate traversal. Files contribute their logical lengths and marker bits. Individual file paths are discarded.

The detector retains at most 12,000 relevant directory observations within an estimated 16 MiB observation budget, with capacity reserved for project markers. After traversal, it resolves records in parent-first order. A project can supply more than one ecosystem. Rules select immediate, grandparent, or nearest relevant project ownership. A classified artifact owns its whole measured subtree, so descendant artifacts and projects are excluded from the artifact totals. Known dependency and protected trees skip project detection while still contributing to general scan totals.

`src/app/artifacts.rs` builds search and sort indexes on the scan worker. The UI filters the retained records in memory and renders 12 rows per page. Cancelling, encountering access errors, or exceeding an observation limit marks results partial.

To add a detector, register contextual markers in `src/detectors/rules.rs`, choose an ownership relationship, category, confidence, and review classification, and add positive and false-positive fixtures under `src/scanner/tests/`. Use metadata already available during traversal and keep each rule independent of Slint.

## Global developer storage

The Development Storage workflow separates discovery from measurement. Static providers build typed location plans from injected known folders, a fixed environment-variable allowlist, and session-only custom roots. Discovery verifies expected directories or a bounded set of well-known child layouts. It caps the preview at 512 locations, inspects up to 1,024 immediate entries per layout, and shows notices for invalid settings and incomplete discovery.

The Windows adapter resolves the current user's known folders and checks drive-letter device mappings before probing paths. The scanner opens directory components relative to their parent handles and rejects reparse points. Discovery identifies duplicate roots using the volume serial number and file ID, and retains a normalized volume path for ancestry checks. Measurement verifies the directory still matches its discovery identity before reusing the opened handle. [Windows file identity](https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_id_info) and [normalized handle paths](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew)

Each discovered descendant has its own boundary. The shared walker skips separately listed descendants when measuring a parent, even when the descendant is unchecked. Each selected row contributes its own logical total once. The global worker uses the same iterative scanner without project detection. Android snapshot and virtual disk summaries come from metadata in that same pass. Hard-linked file names are counted individually. Project and global scans keep their own totals. A combined cross-scan total would require additional overlap reconciliation.

The shared scan controller runs one folder picker, project scan, discovery, or measurement job at a time. Worker threads replace a progress snapshot and the Slint timer polls it. Storage scan IDs guard against stale updates. Preview scope shows selected drives before measurement. Rust owns the in-memory inventory and filters, and Slint displays up to ten rows per page. Risk, confidence, and measurement status are separate fields.

See the [provider guide](development-storage.md) for adding location rules and fixtures.

## Update Leftovers

`src/updates.rs` inspects the immediate files in known JetBrains Toolbox download folders, VS Code update caches, and the current user's Windows Downloads folder. It resolves redirected Downloads through Windows Known Folders and uses the shared handle-relative inspection API on direct local volumes. Inspection skips reparse points and offline entries. The worker uses directory metadata for file names, modification times, and logical sizes. [JetBrains Toolbox cache](https://www.jetbrains.com/help/toolbox-app/frequently-asked-questions.html) and [VS Code Windows updater](https://github.com/microsoft/vscode/blob/main/src/vs/platform/update/electron-main/updateService.win32.ts)

The scanner combines location, filename, and package type with a 30-day modification-age threshold. That age indicates how long the file has gone without a recorded write. A package may still be needed for an update or an offline install. The worker checks at most 10,000 entries per location and retains the largest 256 matches, with notices for incomplete checks and cancellation. The page shows eight rows at a time and routes Explorer and clipboard actions through current resource IDs. Cleanup for these files is manual through Explorer or the vendor's cache controls.

## Storage Analyzer

Each project scan collects directory summaries in the existing traversal. It retains the largest twelve children of the root and six children per retained folder for the next two levels. This caps each published hierarchy at 517 nodes. Relative names share their parent context, and full paths are built from the retained route as needed. Each expanded node has disjoint child, direct-file, and omitted-child buckets. Unavailable entries affect completeness and contribute only the bytes actually observed.

The scan worker builds project, artifact, and ecosystem projections from the detector results. Each artifact has one owning project and one ecosystem for byte accounting. Multi-ecosystem projects may appear in more than one ecosystem's project count. The global scan worker builds separate resource, tool, ecosystem, drive, category, and risk projections. Project and global measurements can overlap and remain separate from each other and from Windows capacity.

The UI retains two project scan snapshots and the current global analysis. It browses up to 512 rows per view, renders twelve rows per page, and debounces search and resize. Rust computes the treemap by deterministic balanced binary splits along the longest axis. At most 80 tiles reach Slint. Smaller positive-size rows are grouped for chart display, and zero or unknown sizes stay in the list. Geometry uses viewport-relative coordinates and is recalculated after a resize settles.

Comparison checks the verified volume, directory ID, and normalized root path. Only complete scans are eligible. Root totals cover all measured data. If either snapshot omits children, per-directory comparison uses the intersection of both retained lists. Scan snapshots remain in memory, and local export is planned.

## Cleanup planning and execution

The existing scanner records a bounded set of project and relevant target identities while it still holds directory handles. Cleanup derives a separate, bounded candidate registry from the latest scan. Slint passes candidate IDs. Rust retains paths, ownership, measurements, and evidence and remains responsible for eligibility.

A preview request snapshots the selection, exclusions, scope, and session, scan, and revision identifiers. A worker uses read-only handle-relative directory enumeration to verify the scope, project marker, target identity, protected-content policy, and measured counts. Canonical component ancestry and filesystem IDs reject overlapping operations. Slint polls a single progress snapshot through the shared scan controller, which runs one preview, scan, or folder picker at a time. User cancellation preserves already validated results and stops further checking.

Feature 06 originally stopped after publishing an immutable preview. The application had no production authorization, removal worker, or confirmation callback. Feature 06D adds a one-use permanent-removal capability that consumes the exact preview after the user opens confirmation and acknowledges the operation. Selection changes, exclusions, and newer scans invalidate the preview.

A completed traversal can produce a cleanup candidate even when an unrelated subtree failed to scan. Each candidate still requires its own complete measurement and verified identities for the scope, owner, and target. The confirmation and worker use the same subset of the immutable preview, limited to candidates that passed every check. Blocked candidates stay visible with their rejection reasons.

The Windows backend supports the project-local cleanup allowlist on direct local NTFS. A bounded manifest records each approved entry's parent ID, name, file ID, size, timestamps, and link count. Execution pins the ancestor chain and reopens every descendant relative to a verified parent handle. It compares the entire candidate with the preview before removing any entry. It releases each held handle after removal, deepest entries first. Shared files in Node and Cargo artifacts are reopened by approved name under a held parent, then unlinked individually without removing aliases in other directories. The executor verifies the target's absence from its pinned parent. NTFS refuses to remove a directory while a newly added child remains, so that candidate can report partial removal.

The shared job controller prevents conflicting scans while removal runs. Cancellation is cooperative between operations. Completion invalidates project analysis and cleanup selections, refreshes drive capacity, and offers an explicit rescan. Available-space samples use the same pinned parent before and after each target. The result separates this observed change from logical byte counts. [Cleanup safety](cleanup-safety.md)

A measured default npm or Arduino download cache can supply a separate one-item cleanup plan. Discovery supplies the target identity and preview records the cache parent's identity. Execution checks them again and rebuilds the manifest against the provider's layout policy. The npm rule recognizes the content-addressed layout. The Arduino rule checks for a board or library index in `Arduino15` and allows only staged archives in the known layout. Environment overrides and custom locations remain available for measurement. Global cleanup invalidates the Development Storage inventory and its Analyzer datasets.

File actions resolve a view and resource ID in the current Rust model. Explorer and elevation run on dedicated STA workers. Explorer validation holds the local directory route open during the Shell request. Copy path transfers the original native UTF-16 path to the clipboard. Direct deletion creates a one-item request in the same session as the current bulk selection. Both use the same preview, single-use authorization, and executor.

The job controller reserves its idle slot for an explicit administrator restart. Windows UAC launches the current executable without arguments. The original window closes after the worker verifies an elevated child token and GUI startup. Each process builds its own session, regardless of which Windows account supplies credentials. [Windows desktop actions](windows-integration.md)
