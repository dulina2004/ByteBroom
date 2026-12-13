# ByteBroom

ByteBroom is a local Windows storage analyzer and cleanup utility built with Rust and Slint. It walks selected volumes to find storage consumers, records the evidence behind its classifications, and lets you inspect locations before approving supported cleanup.

## Deep Scan and storage discovery

1. Open **Deep Scan**, select one or more local drives, or choose a folder. Clear checked drives for a folder-only scan. **Fast Scan** records accessible storage and basic file and project classifications. **Deep Scan** adds ownership, leftovers and cache heuristics. Use **Refresh** while scanning to browse committed entries. Open folders have incomplete totals until their last child is processed. Pause or cancel as needed. Use **Scan coverage** to inspect access failures, links, offline items and exclusions.
2. Use **Storage explorer** to open indexed folders, sort and search paths, or select a treemap tile. **Large files** and **Unknown storage** rank data across selected locations. **Categories** shows attributed file allocation. Treemaps represent the current page of rows.
3. Review **Recommendations**, **Developer artifacts**, **Installed applications**, and **Application leftovers**. A leftover finding requires a previously registered installation at the same path and missing current registration evidence. Check ownership and regenerability before acting.
4. Choose an indexed folder and select **Find duplicates** to read eligible files of at least 1 MiB. ByteBroom confirms content groups with BLAKE3 and excludes hard links from this workflow. Duplicate matches are available for inspection.
5. Use **System storage → Windows Storage settings** for Windows-managed cleanup. In supported personal folders, the Deep Scan cart can review individually selected archives, installers, or media files for permanent removal. Developer artifacts can open the project scan and its cleanup workflow.
6. Use **Storage history** to reopen a saved snapshot and compare its attributed allocation with the preceding complete scan of the same scope. **Cleanup history** shows actual permanent-removal records, errors and available-space samples.

Choose **Analyze snapshot** on a saved Fast result to add deeper analysis without walking the filesystem again. The original measurement date stays visible. Run another scan to measure changes. Indexed file cleanup requires completed analysis and independent validation. [Scan diagnostics and benchmarks](docs/scan-performance.md)

Deep Scan keeps its SQLite inventory under `%LOCALAPPDATA%\ByteBroom`. Inventory settings persist the theme, selected drive defaults, exclusions, size threshold and scan retention. Use **Clear scan history** to clear saved snapshots. On a corrupt database, close ByteBroom and move `storage-v1.sqlite3` and its associated WAL and SHM files together to a separate backup directory, then restart to create a new inventory.

Logical bytes are file lengths. NTFS attributed allocation assigns each file identity's allocation to the first encountered name, so multiple hard links can show different attributed values while sharing underlying storage. Partial coverage, metadata and snapshots can produce a gap between attributed bytes and Windows drive usage. An exact fresh-install comparison requires a compatible reference profile.

Deep Scan pipelines filesystem reads and SQLite writes. It can use up to four reader threads across selected locations. When Windows reports no seek penalty for a disk, two selected locations on that disk can run concurrently. Other locations on the same disk run one at a time.

## Project Scan

The dashboard shows the drive letters visible to the current Windows session, with volume labels when available, drive types, capacities, and usage. Select **Refresh** to update the snapshot. Totals reflect the listed drive letters. Capacities use binary units such as GiB and TiB.

Select **Project Scan → Scan a folder…** to start a focused developer-storage scan. The page shows live counts and elapsed time, then lists up to twelve of the largest immediate subdirectories. Select **Cancel Scan** to stop and keep partial results. The scanner reports inaccessible entries and skips symbolic links, junctions, mount points, and other reparse points. Scanning accepts direct local Windows drives.

Scan totals sum logical file lengths, which can differ from allocated disk space. Each hard-linked name counts as a separate entry. Results reflect the metadata seen during the scan as the filesystem changes.

The desktop shell uses Rust 2024 and Slint 1.19.0 with the Winit backend and Slint's native software renderer. Cargo compiles the Slint files during the build.

## Storage Analyzer

Select **View analyzer** after a scan. Click a treemap tile or choose its row to inspect it. Use **Explore folder** and the breadcrumbs to navigate retained summaries. At the retained depth limit, **Analyze this folder** starts an explicit read-only scan of that folder. Search, size presets, category and status filters, and sorting apply to the current view.

Choose **Projects**, **Developer artifacts**, or **Project ecosystems** to compare detected artifact sizes. The global modes use the latest Development Storage inventory and group it by tool, ecosystem, drive, category, or risk. The dashboard separately reports Windows capacity and flags drives at 90% and 97% usage.

ByteBroom keeps the latest two folder scans in memory and compares them when they have the same verified scope and complete measurements. [How to interpret the Analyzer](docs/storage-analyzer.md)

## Developer Artifacts

After a scan, open **Artifacts** in the sidebar or select **View artifacts**. Search names and paths, filter by ecosystem, category, classification, or minimum size, and group results by project. Select **Details** to see the evidence, logical size, regeneration requirements, and warnings.

| Ecosystem | Examples of detected project-local artifacts |
| --- | --- |
| JavaScript / TypeScript | `node_modules`, Next.js, Nuxt and SvelteKit output, Turborepo, Parcel, Angular and Vite caches, verified coverage, and some `dist` output |
| Rust / Cargo | Project or workspace `target` |
| Python | Environments with `pyvenv.cfg`, tox with supporting evidence, bytecode, pytest, mypy, and Ruff caches |
| Java / Gradle and Maven | Project-local `.gradle`, Gradle module `build` with output markers, and Maven `target` |
| .NET and Flutter / Dart | Project `bin` and `obj`, `.dart_tool`, and Flutter `build` with generated output markers |

**High** confidence means the rule found stronger project or output evidence. **Contextual** means the layout is consistent with the tool and may need manual verification. Review classifications distinguish regenerable caches, artifacts that need setup to reproduce, and output that merits manual review. Exported deliverables and locally modified dependencies may be difficult to replace.

Detection uses directory names and metadata within the selected scope. Custom output paths and undeclared workspace relationships can be missed. Results are marked partial after cancellation, access errors, or a retention limit. Detected logical size can differ from both allocated and reclaimable disk space.

## Development Storage

Open **Dev Storage** and select **Discover locations** to preview global developer storage. Choose one provider or search all supported tools. Review the listed paths and drives, exclude any locations you want to leave out, and select **Measure selected**. Choose a provider and select **Custom paths…** to add a documented tool directory for this session. Custom paths and environment overrides start unchecked.

The inventory covers 24 tool providers across package managers, build tools, Arduino IDE and CLI, Android SDKs and virtual devices, IDEs, browser automation, and machine learning. Browse measured and unmeasured results by tool, drive, ecosystem, classification, confidence, or measurement status. The details explain why each resource was found and what it contains. Android virtual devices, editor backups, and local history are marked protected.

Discovery uses local Windows directory metadata and supported paths. ByteBroom keeps project and global scan totals separate, skips network paths and reparse points, and reports logical sizes. Configuration-file discovery, Docker, WSL, and allocated-size estimation are planned. [Supported locations, overrides, and limits](docs/development-storage.md)

## Update Leftovers

Open **Update Leftovers** and select **Scan for leftovers**. ByteBroom checks JetBrains Toolbox downloads, including IntelliJ IDEA update packages, VS Code update caches, and the top level of your Windows Downloads folder. Results show packages last modified at least 30 days ago, with the largest first. Each row shows its logical size, full path, and why it matched.

Select **Show location** to review a package in File Explorer or **Copy path** to save its location. Treat the date as a review signal because an older package may still be needed for a pending update or an offline install. The scan is read-only.

## Cleanup

Scan the folder containing the project manifest. Open **Cleanup** or select **Review in Cleanup** in an artifact's details. Click **Add to cleanup** next to each folder you want to remove, then click **Preview cleanup**. Review the paths, select **Review permanent deletion…**, acknowledge permanent removal, and click **Permanently delete**. ByteBroom verifies the outcome and refreshes drive capacity. Use **Rescan affected scope** for new analysis results.

Permanent deletion supports verified project-local `node_modules`, Cargo `target`, and Python `__pycache__`, `.pytest_cache`, `.mypy_cache`, and `.ruff_cache` on direct local NTFS volumes. For the global npm download cache, choose npm in **Dev Storage**, discover and measure its default cache, open **Details**, and select **Delete folder…**. Confirmation covers the items marked **Ready to delete**. The result reports logical file lengths and observed available-space changes separately. [Cleanup safety and coverage](docs/cleanup-safety.md)

For Arduino package downloads, finish any installations and close Arduino IDE or CLI. Open **Cleanup → Review global caches**, choose **Arduino IDE / CLI**, then select **Discover locations → Measure selected → Details → Delete folder…**. The default staging cache is `%LOCALAPPDATA%\Arduino15\staging`. Cleanup validates the archive layout and preserves installed boards, tools, libraries, and sketches outside staging. [Arduino and other download caches](docs/development-storage.md#download-cache-cleanup)

For a single artifact, open its details and choose **Delete folder…**. ByteBroom checks that folder and opens its own confirmation. Use **Open folder**, **Show location**, or **Copy path** to inspect a resource. In **Settings → Windows permissions**, **Run as Administrator** restarts ByteBroom through Windows UAC. Scan again after an elevated restart. [Windows desktop actions](docs/windows-integration.md)

## Windows development

- Use [stable Rust and Cargo via rustup](https://rustup.rs/) with Rust 1.95 or newer and the `x86_64-pc-windows-msvc` target.
- In Visual Studio Installer, select **Desktop development with C++** with the x64 MSVC toolset and a Windows SDK. Rust uses the MSVC linker and the SDK import libraries. [Microsoft's Rust setup guide](https://learn.microsoft.com/en-us/windows/dev-environment/rust/setup)
- Git is useful for contributing. The Rust build requires Cargo and the Windows tools above.

In a PowerShell window opened after toolchain setup, run:

```powershell
cargo build --locked
cargo run --locked
```

If Cargo is installed and PowerShell cannot find it, add the rustup bin directory for that session with `$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"`. If a build reports `link.exe` missing, use Visual Studio Installer to add the C++ workload and reopen the terminal.

In the app, use the sidebar or Tab and Enter to move between pages. For a quick smoke test, select **Scan a folder…** and choose a small fixture with known file sizes.

Build and package the Windows executable with the following commands. Unzip the portable package and run `bytebroom.exe`. Data remains in the current user's local application data folder. The portable archive is unsigned and needs clean-machine validation before public distribution.

```powershell
cargo build --release --locked
powershell -NoProfile -File scripts/package-portable.ps1
```

A current MinGW-w64 GNU toolchain with GCC, binutils and windres also supports a Windows build. Put its `bin` directory first in `PATH` and use the matching Rust host toolchain.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo +stable-x86_64-pc-windows-gnu run --locked
cargo +stable-x86_64-pc-windows-gnu build --release --locked
```

Some WinLibs toolchains ship a default manifest object that conflicts with an embedded application manifest. If the linker reports `.rsrc merge failure: multiple non-default manifests`, use a toolchain without that object or move the object aside in your local toolchain copy and rebuild. [WinLibs linker issue](https://github.com/brechtsanders/winlibs_mingw/issues/299)

## Contributing

Read [Repository Guidelines](AGENTS.md) and [Architecture](docs/architecture.md). Use focused pull requests, describe what you verified, and add screenshots for visual changes. Keep `Cargo.lock` in version control. See the [Roadmap](docs/roadmap.md) for upcoming work.

```powershell
cargo fmt --all -- --check
cargo check --locked
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

## Licensing

ByteBroom's project license is pending. Before distributing builds, select ByteBroom's license and a compatible Slint licensing option. Slint offers GPLv3 for GPL-compatible open-source distribution, a royalty-free option with Slint attribution requirements for desktop applications, and a commercial option. Review the complete terms, including the required attribution if choosing the royalty-free option. [Slint licensing](https://github.com/slint-ui/slint/blob/v1.19.0/LICENSE.md)
