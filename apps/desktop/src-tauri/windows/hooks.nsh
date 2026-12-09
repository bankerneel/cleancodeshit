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

!macro CCS_CHECK_TRUSTED_SID SID_REG LABEL
  ${If} ${SID_REG} != "S-1-5-18"
  ${AndIf} ${SID_REG} != "S-1-5-32-544"
  ${AndIf} ${SID_REG} != "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    System::Call "kernel32::LocalFree(p R3)"
    Abort "Untrusted ${LABEL} SID during AllUsers install."
  ${EndIf}
!macroend

!macro CCS_ASSERT_TRUSTED_ACL TARGET_PATH ALLOW_ROOT_APPEND REQUIRE_PROTECTED
  StrCpy $R0 "${TARGET_PATH}"
  StrCpy $R1 0
  StrCpy $R2 0
  StrCpy $R3 0
  System::Call "advapi32::GetNamedSecurityInfoW(w R0, i 1, i 5, *p .R1, p 0, *p .R2, p 0, *p .R3) i .r0"
  ${If} $0 <> 0
  ${OrIf} $R1 = 0
  ${OrIf} $R2 = 0
  ${OrIf} $R3 = 0
    ${If} $R3 <> 0
      System::Call "kernel32::LocalFree(p R3)"
    ${EndIf}
    Abort "Failed reading owner or DACL for per-machine path."
  ${EndIf}

  !if "${REQUIRE_PROTECTED}" == "1"
    System::Call "*(i 0) p .R4"
    ${If} $R4 = 0
      System::Call "kernel32::LocalFree(p R3)"
      Abort "Out of memory reading DACL control flags."
    ${EndIf}
    System::Call "advapi32::GetSecurityDescriptorControl(p R3, p R4, *i .r0) i .r1"
    System::Call "*$R4(&i2 .r2)"
    System::Free $R4
    ${If} $1 = 0
      System::Call "kernel32::LocalFree(p R3)"
      Abort "GetSecurityDescriptorControl failed for per-machine path."
    ${EndIf}
    IntOp $2 $2 & 0x1000
    ${If} $2 <> 0x1000
      System::Call "kernel32::LocalFree(p R3)"
      Abort "Refusing unprotected DACL on per-machine path."
    ${EndIf}
  !endif

  StrCpy $R4 0
  System::Call "advapi32::ConvertSidToStringSidW(p R1, *p .R4) i .r0"
  ${If} $0 = 0
  ${OrIf} $R4 = 0
    System::Call "kernel32::LocalFree(p R3)"
    Abort "Could not decode owner SID for per-machine path."
  ${EndIf}
  System::Call "*$R4(&w128 .R5)"
  System::Call "kernel32::LocalFree(p R4)"
  !insertmacro CCS_CHECK_TRUSTED_SID $R5 "owner"

  System::Call "*(i 0, i 0, i 0) p .R4"
  ${If} $R4 = 0
    System::Call "kernel32::LocalFree(p R3)"
    Abort "Out of memory reading DACL size information."
  ${EndIf}
  System::Call "advapi32::GetAclInformation(p R2, p R4, i 12, i 2) i .r0"
  System::Call "*$R4(i .r8, i, i)"
  System::Free $R4
  ${If} $0 = 0
    System::Call "kernel32::LocalFree(p R3)"
    Abort "GetAclInformation failed for per-machine path."
  ${EndIf}

  !if "${ALLOW_ROOT_APPEND}" == "1"
    StrCpy $R6 0x520D0152
  !else
    StrCpy $R6 0x520D0156
  !endif

  StrCpy $7 0
  ${While} $7 < $8
    StrCpy $R4 0
    System::Call "advapi32::GetAce(p R2, i r7, *p .R4) i .r0"
    ${If} $0 = 0
    ${OrIf} $R4 = 0
      System::Call "kernel32::LocalFree(p R3)"
      Abort "GetAce failed for per-machine path."
    ${EndIf}
    System::Call "*$R4(&i1 .r1, &i1 .r2, &i2 .r3, i .r4)"
    IntOp $3 $3 & 0xFFFF
    IntOp $5 $2 & 0x08
    ${If} $5 = 0
      ${If} $1 = 1
        ; Access-denied ACEs never grant write permissions.
      ${ElseIf} $1 <> 0
        System::Call "kernel32::LocalFree(p R3)"
        Abort "Refusing unexpected ACE type on per-machine path."
      ${Else}
        IntOp $5 $4 & $R6
        ${If} $5 <> 0
          ${If} $3 < 12
            System::Call "kernel32::LocalFree(p R3)"
            Abort "Refusing truncated ACE on per-machine path."
          ${EndIf}
          IntOp $5 $R4 + 8
          System::Call "advapi32::IsValidSid(p r5) i .r0"
          ${If} $0 = 0
            System::Call "kernel32::LocalFree(p R3)"
            Abort "Refusing invalid ACE SID on per-machine path."
          ${EndIf}
          StrCpy $3 0
          System::Call "advapi32::ConvertSidToStringSidW(p r5, *p .r3) i .r0"
          ${If} $0 = 0
          ${OrIf} $3 = 0
            System::Call "kernel32::LocalFree(p R3)"
            Abort "Could not decode writable ACE SID on per-machine path."
          ${EndIf}
          System::Call "*$3(&w128 .R5)"
          System::Call "kernel32::LocalFree(p r3)"
          !insertmacro CCS_CHECK_TRUSTED_SID $R5 "writable ACE"
        ${EndIf}
      ${EndIf}
    ${EndIf}
    IntOp $7 $7 + 1
  ${EndWhile}

  System::Call "kernel32::LocalFree(p R3)"
!macroend

!macro CCS_HARDEN_PER_MACHINE_DIR DIR_PATH
  !insertmacro CCS_ASSERT_LOCAL_ATTR "${DIR_PATH}" 1
  ; Strip any leftover explicit ACEs cleanly from inherited defaults, then lock
  ; inheritance and apply protected DACL + Administrators group ownership.
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${DIR_PATH}" /reset'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not reset preexisting ACEs on per-machine directory."
  ${EndIf}
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${DIR_PATH}" /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)(F)" "*S-1-5-32-544:(OI)(CI)(F)" "*S-1-5-32-545:(OI)(CI)(RX)" "*S-1-15-2-1:(OI)(CI)(RX)" "*S-1-15-2-2:(OI)(CI)(RX)"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not lock per-machine DACL on install directory."
  ${EndIf}
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${DIR_PATH}" /setowner "*S-1-5-32-544"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not assign Administrators owner on install directory."
  ${EndIf}
!macroend

!macro CCS_HARDEN_PER_MACHINE_FILE FILE_PATH
  !insertmacro CCS_ASSERT_LOCAL_ATTR "${FILE_PATH}" 0
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "${FILE_PATH}" /reset'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Abort "Could not reset preexisting ACEs on installed file."
  ${EndIf}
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

!macro CCS_HARDEN_IF_PRESENT FILE_PATH
  StrCpy $R0 "${FILE_PATH}"
  System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
  ${If} $0 <> -1
    !insertmacro CCS_HARDEN_PER_MACHINE_FILE "${FILE_PATH}"
  ${EndIf}
!macroend

!macro CCS_VALIDATE_PREEXISTING_SUBTREE ROOT_DIR RECURSE_LICENSES
  FindFirst $R7 $R8 "${ROOT_DIR}\*.*"
  ${If} $R7 != ""
    ${Do}
      ${If} $R8 == ""
        ${ExitDo}
      ${EndIf}
      ${If} $R8 != "."
      ${AndIf} $R8 != ".."
        StrCpy $R0 "${ROOT_DIR}\$R8"
        System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
        ${If} $0 = -1
          FindClose $R7
          Abort "Inaccessible preexisting entry in per-machine install path."
        ${EndIf}
        IntOp $1 $0 & 0x0400
        ${If} $1 <> 0
          FindClose $R7
          Abort "Refusing preexisting reparse point in per-machine install path."
        ${EndIf}
        IntOp $1 $0 & 0x0010
        !if "${RECURSE_LICENSES}" == "1"
          ${If} $R8 == "cleancodeshit-desktop.exe"
          ${OrIf} $R8 == "ccs-elevate.exe"
          ${OrIf} $R8 == "uninstall.exe"
            ${If} $1 <> 0
              FindClose $R7
              Abort "Unexpected directory blocking per-machine executable path."
            ${EndIf}
          ${EndIf}
        !else
          ${If} $1 <> 0
            FindClose $R7
            Abort "Unexpected subdirectory inside per-machine licenses directory."
          ${EndIf}
        !endif
      ${EndIf}
      FindNext $R7 $R8
    ${Loop}
    FindClose $R7
  ${EndIf}
!macroend

; Runs before Tauri extracts any files or writes uninstall.exe. Validates
; trusted root/ancestors and preexisting target entries, creates or validates
; $INSTDIR safely, strips any prior explicit ACEs, and locks $INSTDIR first.
!macro NSIS_HOOK_PREINSTALL
  ${If} $MultiUser.InstallMode == "AllUsers"
    ${If} $INSTDIR == "$PROGRAMFILES64\${PRODUCTNAME}"
      StrCpy $R9 "$PROGRAMFILES64" 3
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$R9" 1
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$R9" 1 0
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$PROGRAMFILES64" 1
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$PROGRAMFILES64" 0 0

      StrCpy $R0 "$INSTDIR"
      System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
      ${If} $0 = -1
        System::Call "kernel32::GetLastError() i .r0"
        ${If} $0 <> 2
          Abort "Refusing inaccessible AllUsers install target."
        ${EndIf}
        ClearErrors
        CreateDirectory "$INSTDIR"
        ${If} ${Errors}
          Abort "Could not create AllUsers install directory."
        ${EndIf}
        !insertmacro CCS_ASSERT_LOCAL_ATTR "$INSTDIR" 1
      ${Else}
        !insertmacro CCS_ASSERT_LOCAL_ATTR "$INSTDIR" 1
        !insertmacro CCS_VALIDATE_PREEXISTING_SUBTREE "$INSTDIR" 1
        StrCpy $R0 "$INSTDIR\licenses"
        System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
        ${If} $0 <> -1
          !insertmacro CCS_ASSERT_LOCAL_ATTR "$INSTDIR\licenses" 1
          !insertmacro CCS_VALIDATE_PREEXISTING_SUBTREE "$INSTDIR\licenses" 0
          !insertmacro CCS_HARDEN_PER_MACHINE_DIR "$INSTDIR\licenses"
        ${EndIf}
      ${EndIf}

      !insertmacro CCS_HARDEN_PER_MACHINE_DIR "$INSTDIR"
      !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\ccs-elevate.exe"
      !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\cleancodeshit-desktop.exe"
      !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\uninstall.exe"
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$INSTDIR" 0 1
      DetailPrint "Validated and pre-locked per-machine target $INSTDIR"
    ${Else}
      Abort "Refusing AllUsers install outside $PROGRAMFILES64\${PRODUCTNAME}."
    ${EndIf}
  ${EndIf}
!macroend

; Runs after Tauri copies files into $INSTDIR and writes uninstall.exe.
; Hardens every installed file, strips any inherited or prior explicit ACEs, and
; verifies actual owner, protected DACL, and runtime helper trust before exit.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $MultiUser.InstallMode == "AllUsers"
    ${If} $INSTDIR == "$PROGRAMFILES64\${PRODUCTNAME}"
      StrCpy $R9 "$PROGRAMFILES64" 3
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$R9" 1
      !insertmacro CCS_ASSERT_LOCAL_ATTR "$PROGRAMFILES64" 1
      !insertmacro CCS_HARDEN_PER_MACHINE_DIR "$INSTDIR"
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\ccs-elevate.exe"
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\cleancodeshit-desktop.exe"
      !insertmacro CCS_HARDEN_PER_MACHINE_FILE "$INSTDIR\uninstall.exe"

      StrCpy $R0 "$INSTDIR\licenses"
      System::Call "kernel32::GetFileAttributesW(w R0) i .r0"
      ${If} $0 <> -1
        !insertmacro CCS_HARDEN_PER_MACHINE_DIR "$INSTDIR\licenses"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\cleancodeshit.txt"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\archivo-black.txt"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\ibm-plex-mono.txt"
      ${EndIf}

      !insertmacro CCS_ASSERT_TRUSTED_ACL "$INSTDIR" 0 1
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$INSTDIR\ccs-elevate.exe" 0 1
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$INSTDIR\cleancodeshit-desktop.exe" 0 1
      !insertmacro CCS_ASSERT_TRUSTED_ACL "$INSTDIR\uninstall.exe" 0 1

      nsExec::ExecToStack '"$INSTDIR\cleancodeshit-desktop.exe" --check-admin-retry'
      Pop $0
      Pop $1
      ${If} $0 != "0"
        Abort "Installed AllUsers binaries failed runtime helper trust verification."
      ${EndIf}
      DetailPrint "Verified per-machine Administrators ownership, protected DACL, and helper trust in $INSTDIR"
    ${Else}
      Abort "Refusing AllUsers hardening outside $PROGRAMFILES64\${PRODUCTNAME}."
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
