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

!macro CCS_ASSERT_LOCAL_ATTR TARGET_PATH EXPECT_DIR
  StrCpy $R0 "${TARGET_PATH}"
  System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
  ${If} $0 = -1
    Abort "Missing expected installation path during per-machine hardening."
  ${EndIf}
  IntOp $1 $0 & 0x0400
  ${If} $1 <> 0
    Abort "Refusing reparse point inside per-machine installation path."
  ${EndIf}
  IntOp $1 $0 & 0x0010
  !if "${EXPECT_DIR}" == "1"
    ${If} $1 = 0
      Abort "Expected directory inside per-machine installation path."
    ${EndIf}
  !else
    ${If} $1 <> 0
      Abort "Expected file inside per-machine installation path."
    ${EndIf}
  !endif
!macroend

!macro CCS_HARDEN_PER_MACHINE_FILE FILE_PATH
  !insertmacro CCS_ASSERT_LOCAL_ATTR "${FILE_PATH}" 0
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${FILE_PATH}" /inheritance:r /grant:r "*S-1-5-18:(F)" "*S-1-5-32-544:(F)" "*S-1-5-32-545:(RX)" "*S-1-15-2-1:(RX)" "*S-1-15-2-2:(RX)"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not lock per-machine DACL on installed file."
  ${EndIf}
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${FILE_PATH}" /setowner "*S-1-5-32-544"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not assign Administrators owner on installed file."
  ${EndIf}
!macroend

; Runs after Tauri copies files into $INSTDIR. Hardens only genuine per-machine
; installs inside $PROGRAMFILES64\${PRODUCTNAME} after checking for reparse
; points so owner (Administrators group S-1-5-32-544) and protected DACL are
; deterministic regardless of the installing admin's personal TokenOwner.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $MultiUser.InstallMode == "AllUsers"
    ${If} $INSTDIR == "$PROGRAMFILES64\${PRODUCTNAME}"
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$PROGRAMFILES64" 1
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$INSTDIR" 1
      nsExec::ExecToStack '"$SYSDIR\icacls.exe" "$INSTDIR" /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)(F)" "*S-1-5-32-544:(OI)(CI)(F)" "*S-1-5-32-545:(OI)(CI)(RX)" "*S-1-15-2-1:(OI)(CI)(RX)" "*S-1-15-2-2:(OI)(CI)(RX)"'
      Pop $0
      Pop $1
      ${If} $0 != "0"
        Abort "Could not lock per-machine DACL on install directory."
      ${EndIf}
      nsExec::ExecToStack '"$SYSDIR\icacls.exe" "$INSTDIR" /setowner "*S-1-5-32-544"'
      Pop $0
      Pop $1
      ${If} $0 != "0"
        Abort "Could not assign Administrators owner on install directory."
      ${EndIf}
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\ccs-elevate.exe"
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\cleancodeshit-desktop.exe"
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\uninstall.exe"
      DetailPrint "Applied per-machine Administrators ownership and DACL to $INSTDIR"
    ${EndIf}
  ${EndIf}
!macroend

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
