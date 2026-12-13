# Cleanup safety

## Manual file cart

Deep Scan can review individually selected archives, disk images, installers, media and PDFs under the current Windows user's supported personal folders. The cart accepts up to 32 files from the latest usable inventory. The preview checks the live object on direct local NTFS, including its identity, scan timestamps, allocation, parent route, reparse state, link count and alternate streams. Registered application locations, exclusions and verified duplicate matches are ineligible.

The final confirmation lists the exact paths and current allocation. Approval covers permanent removal and is consumed once. ByteBroom reopens targets relative to pinned ancestors, checks them against the preview, verifies their absence after deletion, and records failures and free-space samples. A rescan produces a new inventory snapshot after cleanup. The directory-artifact workflow below applies its own contextual allowlist.

Feature 06 originally published previews only. Feature 06D introduced confirmed permanent deletion for Python bytecode caches and now covers all artifact types in the existing cleanup preview allowlist.

## Available methods

| Resource                                                                                      | Supported behavior                                                                                                                          |
| --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `node_modules`                                                                                | Requires verified JavaScript ownership and individual review. Dependencies will need to be reinstalled.                                     |
| Cargo `target`                                                                                | Requires verified Cargo ownership and build-directory evidence, plus individual review. Compiled output and local deliverables can be lost. |
| `__pycache__`                                                                                 | Requires verified Python ownership and a flat directory of ordinary single-link `.pyc` files.                                               |
| `.pytest_cache`, `.mypy_cache`, `.ruff_cache`                                                 | Requires verified Python ownership. The tools will rebuild their caches when run again.                                                     |
| Default global npm `_cacache` | Permanent deletion after complete measurement, a recognized content-addressed layout, and explicit confirmation from **Dev Storage**. |
| Default Arduino `Arduino15/staging` | Permanent deletion after complete measurement, Arduino index and archive-layout verification, and explicit confirmation from **Dev Storage**. |
| Recycle Bin, other global caches, custom cache paths, virtual environments, installed tools, and ambiguous build output | Removal unavailable. |

Click **Add to cleanup** beside `node_modules`, Cargo `target`, or another eligible folder. **Add low-risk caches on page** covers only selectable caches and is disabled when there are none. Unavailable rows explain whether the scan was interrupted, measurement was incomplete, or the target identity could not be verified. Preview the exact paths, choose **Review permanent deletion…**, then acknowledge and confirm. Authorization is single-use. Cancel leaves the preview and files available for review. Selection changes, exclusions, and rescans invalidate the plan. Preview and execution use the shared worker, and the application retains paths in memory.

The preview marks each selected folder **Ready to delete** or **Skipped**, with a reason. Confirmation applies only to ready items, even if another selected folder fails validation. A completed scan with inaccessible folders can still offer cleanup for separately measured and verified artifacts. A cancelled scan or incomplete measurement of the artifact itself blocks cleanup. Start the scan at the project folder containing the manifest if ByteBroom cannot identify the owner.

**Delete folder…** creates a preview for one candidate. It leaves any bulk selection out of that plan. An administrator restart starts a new process with the same cleanup restrictions and no retained approval. For sharing violations, close the app using the files and review a fresh plan. [Windows desktop actions](windows-integration.md)

## Validation boundary

Permanent deletion requires direct local NTFS. The preview validates ownership and protected-content rules and records entry names, parents, IDs, timestamps, and logical lengths. Execution pins the complete ancestor chain without delete sharing, opens each literal child without following reparse points, and compares the live manifest against the preview. The limits are 32,768 entries per target, 65,536 entries per plan, and a maximum depth of 128 below each target. Named streams, reparse points including junctions, read-only objects, cloud placeholders, embedded repositories, and other protected content block execution. Checks use file metadata. [Windows file open and sharing](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew), [Windows stream metadata](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfileinformationbyhandleex)

Inside verified Cargo `target` and `node_modules` folders, ByteBroom can remove approved hard-link names. It reopens each name under its pinned parent, checks identity and metadata, then verifies that name disappeared. Other aliases and their contents are left intact. Storage shared with a surviving alias remains allocated. Python cache cleanup still blocks hard-linked files. [Windows link disposition](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex)

The executor applies disposition to the approved handles from deepest to shallowest and checks the original target name relative to its pinned parent. NTFS rejects removal of a nonempty directory. Concurrent additions can survive and cause partial removal. Cancellation stops at the next checkpoint and leaves prior changes in place. Unverified outcomes require a new scan. [Windows handle disposition](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_disposition_info), [Nonempty directory disposition behavior](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/12c3dd1c-14f6-4229-9d29-75fb2cb392f6)

The result shows verified removals and logical file lengths. It separately shows the observed change in caller-available space when both samples succeed. Concurrent activity and allocation behavior can affect that observation. [Windows volume information](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryvolumeinformationfile)

The default npm path is `%LOCALAPPDATA%\npm-cache\_cacache`. The preview accepts the recognized content and index layout and an empty temporary-work folder. Unexpected contents, hard links, and other existing safety checks can block the operation. npm may need to redownload packages. Logs, configuration, and sibling folders sit outside the approved target. [npm cache documentation](https://docs.npmjs.com/cli/v11/commands/npm-cache/)

The default Arduino path is `%LOCALAPPDATA%\Arduino15\staging`. A regular `package_index.json` or `library_index.json` in `Arduino15` provides ownership evidence. The preview accepts Arduino's documented archive extensions directly in staging or in its immediate `packages` or `libraries` folders. Partial downloads, unexpected files, deeper directories, reparse points, and hard links block execution. Finish board and library installations and close the IDE or CLI before previewing. Installed boards, tools, indexes, and the sketchbook are outside this cleanup target. An offline reinstall may need the archives again. [Arduino download directory](https://docs.arduino.cc/arduino-cli/configuration/) · [Arduino archive formats](https://docs.arduino.cc/arduino-cli/package_index_json-specification/#installation)

Recycle Bin remains unavailable. The documented Shell recycling operation accepts a Shell item, with no documented way to bind the move to ByteBroom's pinned NTFS handle. Shell deletion flags can also encounter items Windows cannot recycle. [Windows Shell recycling](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-itransfersource-recycleitem), [Windows Shell operation flags](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags)

## Safe testing

Run `cargo test --locked`. Production execution tests scan generated, uniquely owned fixture roots under ignored `target/` data. They verify removal of all six supported artifact types and preservation of source files, manifests, lockfiles, neighboring directories, and unselected artifacts. Regression tests exercise unauthorized calls, cancellation, same-size replacements, junctions, concurrent additions, locked files, hard links, and named streams. Manual checks use disposable fixtures only.
