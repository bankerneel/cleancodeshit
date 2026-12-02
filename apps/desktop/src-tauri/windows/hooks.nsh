; NSIS installer hooks for the Clean Code Shit desktop preview. Tauri includes this
; file from its bundled installer template (bundle > windows > nsis > installerHooks).
;
; Fail-closed uninstall policy:
;
;   Tauri 2.13.0's bundled NSIS template guards `RmDir /r "$APPDATA\${BUNDLEID}"`
;   and `RmDir /r "$LOCALAPPDATA\${BUNDLEID}"` behind `$DeleteAppDataCheckboxState`
;   and `$UpdateMode <> 1` (set by the interactive "Delete the application data"
;   checkbox or `/DELETEAPPDATA`). Both paths are path-recursive: `RmDir /r` can
;   touch Roaming data and can race concurrent directory replacement, and NSIS
;   pathname traversal cannot enforce retained directory lifetimes, handle-relative
;   disposition, or non-pathname read-only attribute handling. WebView2's
;   `ClearBrowsingDataAll` requires a running WebView2 instance and does not remove
;   the `%LOCALAPPDATA%\app.cleancodeshit.desktop` directory.
;
;   Because confined cache removal depends on the pending Windows handle-cleanup
;   boundary in L7, uninstall fails closed:
;
;   - `NSIS_HOOK_PREUNINSTALL` captures `$DeleteAppDataCheckboxState` into
;     `$CCSDeleteRegistryRequested` and clears `$DeleteAppDataCheckboxState` to 0,
;     disabling Tauri's bundled `RmDir /r` block and `/DELETEAPPDATA` folder wipes.
;   - `english.nsh` rewords `deleteAppData` to state that checking the option
;     removes installer registry entries only while preserving cache contents.
;   - `%LOCALAPPDATA%\app.cleancodeshit.desktop`, `%APPDATA%\app.cleancodeshit.desktop`,
;     sibling folders, and junctions/symlinks are preserved in every uninstall mode,
;     including interactive, `/P`, `/S`, `/DELETEAPPDATA`, and `/UPDATE`.
;   - On `/UPDATE`, installer registry keys are preserved as well.

!include LogicLib.nsh

!define CCS_DATA_DIR "app.cleancodeshit.desktop"

; 1 when the interactive checkbox or /DELETEAPPDATA requested installer cleanup.
Var CCSDeleteRegistryRequested

; Runs in `Section Uninstall` before Tauri's bundled delete-app-data block.
; Reading and zeroing `$DeleteAppDataCheckboxState` ensures `RmDir /r` never runs
; on either LocalAppData or Roaming AppData.
!macro NSIS_HOOK_PREUNINSTALL
  !if "${BUNDLEID}" != "${CCS_DATA_DIR}"
    !error "installerHooks expects ${CCS_DATA_DIR} but the bundle identifier is ${BUNDLEID}"
  !endif
  ${If} $DeleteAppDataCheckboxState = 1
    StrCpy $CCSDeleteRegistryRequested 1
  ${Else}
    StrCpy $CCSDeleteRegistryRequested 0
  ${EndIf}
  StrCpy $DeleteAppDataCheckboxState 0
!macroend

; Runs at the end of `Section Uninstall`. When not updating, honors an explicit
; request for installer registry cleanup while preserving all user data and cache.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ${If} $CCSDeleteRegistryRequested = 1
      DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
      DeleteRegKey /ifempty SHCTX "${MANUKEY}"
      DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
      DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
      DeleteRegKey /ifempty HKCU "${MANUKEY}"
    ${EndIf}
    DetailPrint "Preserved LocalAppData and AppData for ${CCS_DATA_DIR} (fail-closed uninstall)"
  ${EndIf}
!macroend
