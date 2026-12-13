# Roadmap

## Current persistent storage workflows

- Deep Scan walks multiple direct local drives or a chosen directory, persists scan history, reports incomplete coverage, and attributes NTFS file allocation by file identity.
- The indexed explorer browses folders, large files, unknown storage, category totals, registry applications, potential leftovers and opt-in duplicate matches.
- The inventory cart reviews eligible personal files for permanent removal. Cleanup History records results from the inventory cart and the focused cleanup workflow.
- The Windows release executable embeds its manifest, icon and product metadata. The portable package script builds an archive from a release executable and its documentation.

## Application shell

- Light native Slint workspace with grouped navigation, shared controls, and distinct confirmation styling for permanent cleanup.
- Windows drive discovery with volume metadata, usage bars, and on-demand refresh.
- Cargo validation commands and Windows release build instructions.

## Read-only drive and folder scan

- Start a read-only scan from a drive card or the Windows folder picker.
- Enumerate off the UI thread with bounded memory, live progress, and cancellation.
- Report logical sizes, inaccessible entries, skipped reparse points, and the largest immediate subdirectories.

## Developer artifact detection

- Identify supported projects and generated directories during read-only scans.
- Browse logical sizes, ownership, confidence, and regeneration guidance by artifact or project.

## Global developer storage

- Implemented a two-stage Windows inventory for supported package managers, Android resources, editors, testing tools, and ML caches.
- Implemented selection by location, scoped measurement, cancellation, and paginated browsing with risk and measurement details.
- Provider discovery covers documented defaults, supported environment overrides, and session-only custom locations. Configuration files, portable layouts, and some version-specific paths remain open. [Provider coverage](development-storage.md)

## Storage Analyzer

- Implemented bounded directory exploration, native treemaps, filtered analysis views, and comparisons for two compatible in-memory directory scans.
- Added project, artifact, ecosystem, and global resource views. Report export and more advanced filters are deferred. [Analyzer guide](storage-analyzer.md)

## Update Leftovers

- Added read-only Windows detection of older JetBrains Toolbox and VS Code update packages and installer files in Downloads, with size, age, match evidence, and Explorer actions.

## Cleanup planning and execution

- Implemented explicit candidate selection, session exclusions, bounded Windows identity checks, and a cancellable read-only dry run.
- Feature 06D supports confirmed permanent deletion for verified local NTFS project artifacts in the cleanup allowlist. Coverage includes `node_modules`, Cargo `target`, and Python bytecode, pytest, mypy, and Ruff caches. Removal runs on the shared worker and reports partial results, verifies target absence, and refreshes capacity.
- The default npm and Arduino download caches support permanent deletion from measured **Dev Storage** results. The provider guide identifies additional download caches and their native cleanup controls. [Cleanup safety](cleanup-safety.md) · [Global cleanup candidates](development-storage.md#download-cache-cleanup)

## Windows desktop actions

- Feature 06E adds Explorer open and reveal, clipboard paths, direct cleanup from eligible artifacts, and an explicit UAC restart with process privilege status. [Windows desktop actions](windows-integration.md)

## Later milestones

- Evaluate additional detector rules against representative fixtures and measure artifact detection overhead on large trees.
- Design protected, host-only Docker and WSL storage reporting.
- Benchmark the parallel full-drive pipeline against larger reproducible fixtures, then evaluate MFT and USN support.
- Extend accounting for alternate streams, additional filesystem identities and shared blocks. Add imported reference profiles and historical growth by directory and application.
- Extend ownership evidence to MSIX and launcher manifests. Add supported servicing and package-manager actions, broader manual folder review, Recycle Bin support and surviving-copy validation for duplicate cleanup.
- Validate the package on clean Windows 10 and Windows 11 machines. Settle project licensing and sign the executable before public distribution.
