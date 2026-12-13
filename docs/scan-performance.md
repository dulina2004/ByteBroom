# Scan performance

The displayed rate averages indexed file names over elapsed discovery time including pauses. Pending batches include senders waiting for a slot in the eight-batch channel. Sustained backlog points to the writer. An empty queue can indicate slow directory access. Check disk activity and free space on both the scanned drive and the inventory drive. Cancellation waits for outstanding filesystem or database calls. Refresh reads a committed page while scanning.

The native reader uses handle-relative NtQueryDirectoryFile with FileIdFullDirectoryInformation. If unsupported, it retries with FileFullDirectoryInformation. Both return metadata with names. Allocation with unverifiable hard-link identity is reported separately. This applies to drives and folders. MFT enumeration, raw MFT parsing and FindFirstFileExW are not active backends. USN records alone cannot supply the allocation, accessibility and individual link names required by the inventory.

In-progress SQLite WAL batches use NORMAL synchronization with automatic checkpoints. An interrupted scan may lose recent progress on power failure. The writer switches to FULL before publishing completion. Cleanup history keeps its own connection settings.

## Incremental behavior

Deep Scan can reuse the latest complete Fast snapshot of the same single NTFS root when access permits. The checkpoint precedes discovery. ByteBroom compares canonical root path, serial number, directory ID, journal ID and retained range. It checks changed file and parent references against the stored scope. A hit, missing file ID, unavailable journal, unsupported record, changed scope, incomplete coverage, configured exclusions, more than 8 MiB of journal history or more than 16,384 distinct references causes full enumeration. Changed subtrees are not patched individually. Journal reuse retains the original measurement time. Like a live scan, it cannot guarantee a consistent point-in-time view of open files. Explicit **Analyze snapshot** always uses historical metadata, even if files have moved. Cleanup separately reopens and verifies targets.

## Reproducing the benchmark

Use a local Windows temp directory with room for the fixture, database and WAL. Creation and removal of the temporary tree are outside the reported scan time. Fixtures include a large file, small temporary files, hard links, nested directories, a locked directory and a junction. BYTEBROOM_RAW adds a separate project scanner traversal first, warming filesystem caches. The inventory reports enumeration with metadata, directory opens with validation, blocked send time, writer receive wait, transaction time, identity checks, insertion, aggregation, classification and registry time. Reader and writer intervals overlap. Transaction time includes automatic checkpoints and excludes connection teardown.

    $env:BYTEBROOM_RAW = '1'
    foreach ($n in 10000,100000,500000,1000000) {
        $env:BYTEBROOM_FILES = "$n"
        cargo test --locked --release benchmark_inventory -- --ignored --nocapture
    }

To compare transaction sizes set BYTEBROOM_BATCH to 1024, 4096, 8192 or 16384. Only test builds honor this override. For a read-only metadata scan of AppData Local set BYTEBROOM_LOCAL to 1 and BYTEBROOM_FILES to a cancellation threshold above the expected number of files. Set TEMP and TMP outside AppData Local first. The benchmark creates its own temporary database and never executes cleanup.

For peak process working set, sampled handle count and CPU time including fixture setup and teardown, run the PowerShell wrapper from the repository. It places scratch data and diagnostic logs under target. The wrapper uses the active Cargo toolchain.

    ./scripts/benchmark-inventory.ps1 -Files 10000,100000 -WarmTraversal
    ./scripts/benchmark-inventory.ps1 -LocalAppData -Files 10000000

## Measurements from the Windows x64 GNU release tests

These are individual runs on one NVMe system. Cache warmth and competing build, fixture and disk activity varied. These numbers include inventory setup, indexing and finalization. They exclude generating and removing the temporary trees. The benchmark process peak includes setup and teardown. A separate traversal uses the project scanner and has different accounting responsibilities.

| Workload | Original | Revised | Revised files/s | Peak working set |
| --- | ---: | ---: | ---: | ---: |
| 10,001 files, 351 accessible directories | unmeasured | 0.270 s | 37,034 | 23.1 MiB |
| 1,200 JavaScript projects, 10,800 files | 2.520 s | 0.302 s | 35,750 | 19.7 MiB |
| 100,001 files, 3,223 directories | 8.004 s | 1.408 s | 71,026 | 40.7 MiB |
| 500,001 files, 16,122 accessible directories | unmeasured | 9.923 s | 50,389 | 47.0 MiB |
| 1,000,001 files, 32,215 accessible directories | unmeasured | 31.198 s | 32,054 | 47.6 MiB |
| AppData Local, 563,036 files, 129,920 directories | unmeasured | 60.700 s | 9,276 | 49.0 MiB |

The project fixture used the same physical tree in both runs. Each project contained package.json and eight .js files under node_modules. The 100,001-file comparison regenerated the same layout and data before the locked directory, deeper tree and junction were added to the benchmark. On the project fixture, 1,024, 4,096, 8,192 and 16,384 entry thresholds took 458, 301, 302 and 294 ms respectively. The 8,192 limit keeps the batch smaller than the largest setting with similar elapsed time.

The old manifest UPDATE could use sized_files(scan,kind,logical), searching the growing directory population per manifest. On a saved scan, the equivalent read-only lookup averaged 407 ms versus 0.012 ms when constrained to children. The replacement directly updates the observed child ID. On the project fixture aggregation including ownership previously took 652 ms. Revised aggregation took 15 ms and classification with ownership took 23 ms. The registry import now shares a transaction.

The 500k and 1M separate traversals took 4.65 and 9.09 seconds. The million-file inventory spent 18.60 seconds publishing transactions, 6.00 seconds inserting metadata, 1.49 seconds on identity checks, 0.27 seconds on directory aggregation and 1.67 seconds on classification including registry work. Its concurrent reader spent 2.37 seconds enumerating metadata, 3.79 seconds opening children and 21.26 seconds sending batches including backpressure. The locked directory produced one expected access failure. The full AppData scan had two access errors. Duplicate content reads were disabled throughout these benchmarks.

The AppData benchmark database was on D, separate from the installed inventory. A concurrent-load cancellation trial around 100,000 files took 2.04 seconds from cancellation to return. A lighter trial on an earlier revision took 103 ms. The writer finishes pending database operations before returning. These times vary with storage latency.
