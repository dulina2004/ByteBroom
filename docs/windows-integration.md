# Windows desktop actions

- **Open folder** opens the selected directory. Drive cards also offer this action.
- **Show location** asks File Explorer to highlight the item in its parent. The app reports when Windows opens the parent without highlighting.
- **Copy path** puts the full native path on the clipboard, including Unicode and spaces. Copy is available for recorded paths that may have gone missing.
- **Delete folder…** previews one eligible developer artifact and asks for an explicit acknowledgement before permanent deletion. The Cleanup page also supports selecting and previewing several artifacts. [Cleanup policy](cleanup-safety.md)

Explorer actions support verified local drive-letter paths. Links and remote paths are rejected. Windows Shell support for very long paths can vary. Navigation and copying also apply to protected resources where the action is otherwise supported. [Explorer item selection](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shopenfolderandselectitems)

## Windows permissions

The sidebar and Settings show the process token's elevation state. ByteBroom starts with the caller's token under the `asInvoker` manifest. **Run as Administrator** is available from Settings and after eligible Windows access errors. First confirm the session restart in ByteBroom, then use the Windows UAC dialog. Active scans, previews, and cleanup must finish or be cancelled first. [Process elevation](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_elevation), [application manifest](https://learn.microsoft.com/en-us/windows/win32/sbscs/application-manifests)

ByteBroom starts the current executable with the Shell `runas` verb. UAC handles any credentials. The new process starts with a fresh scan scope and uses the Windows account that launched it. Cancelling or failing UAC keeps the existing window open. If the original process cannot verify the new process token or GUI startup, both sessions may remain visible. Confirm the new session's status in Settings. [Windows Shell relaunch](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw)

Elevation can help with some access restrictions. It preserves cleanup eligibility, protected paths, identity validation, and the confirmation requirement. In-use files can still fail and require closing the application using them. Restarting never retries a cleanup operation.

Run `cargo test --locked` for path, token, and cleanup tests. Use a generated project with a disposable artifact for any UI removal test.
