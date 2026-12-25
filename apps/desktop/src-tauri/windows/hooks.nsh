; NSIS installer hooks for the Clean Code Shit desktop preview. Tauri includes this
; file from its bundled installer template (bundle > windows > nsis > installerHooks).
;
; Fail-closed uninstall policy:
;
;   Tauri 2.13.1's bundled NSIS template guards `RmDir /r "$APPDATA\${BUNDLEID}"`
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

; "1" when the installer/uninstaller process token is elevated, "0" when it
; is not. Defaults to "1" (fail closed) until CCS_DETECT_ELEVATION runs in
; .onInit / un.onInit before any page, maintenance or extraction.
Var CCSInstallerElevated

; Uninstaller scope state (named vars, because the validation macros use
; the $R registers freely).
Var CCSMachineDir
Var CCSMachineDirLower
Var CCSPfProduct
Var CCSIsMachineScope
Var CCSMachineUninstallPath
Var CCSOrigInstDir
Var CCSFlagUpdate
Var CCSFlagDeleteAppData
Var CCSFlagReloaded
Var CCSIsBoundMachine
Var CCSFinalInstalled
Var CCSFinalRunning
Var CCSFinalOrigDir
Var CCSFinalRegDir
Var CCSFinalTempDir
Var CCSFinalOrigImage
Var CCSChainPath
Var CCSChainPrefix
Var CCSChainChar
Var CCSChainRest
Var CCSCheckOwner
Var CCSCheckProtected
Var CCSCheckRootAppend
Var CCSCheckStrictSids
Var CCSCheckFailMode

!define CCS_DIR_SDDL "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)(A;OICI;FRFX;;;AC)(A;OICI;FRFX;;;S-1-15-2-2)"
!define CCS_FILE_SDDL "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;BU)(A;;FRFX;;;AC)(A;;FRFX;;;S-1-15-2-2)"

!macro CCS_CLOSE_HANDLE HANDLE_REG
  ${If} ${HANDLE_REG} <> 0
  ${AndIf} ${HANDLE_REG} <> -1
    System::Call "kernel32::CloseHandle(p ${HANDLE_REG})"
  ${EndIf}
  StrCpy ${HANDLE_REG} 0
!macroend

; Non-failing canonical path probe for scope binding: opens PATH by
; handle (no reparse following beyond the open flags CCS_OPEN_HANDLE_AT
; uses) and writes the GetFinalPathNameByHandleW result, without the
; \\?\ prefix, into OUTVAR. Any failure (missing path, access denied,
; overlong result) leaves OUTVAR empty instead of aborting, so scope
; logic can treat an empty result as "not bound". Clobbers $R0-$R5
; and $0-$3; callers must not rely on those across a call.
!macro CCS_TRY_FINAL_PATH PATH OUTVAR
  StrCpy ${OUTVAR} ""
  StrCpy $R0 "${PATH}"
  StrCpy $R1 0
  System::Call "kernel32::CreateFileW(w R0, i 0x00020080, i 7, p 0, i 3, i 0x02200000, p 0) p .R1"
  ${If} $R1 <> 0
  ${AndIf} $R1 <> -1
    System::Alloc 2048
    Pop $R5
    ${If} $R5 <> 0
      System::Call "kernel32::GetFinalPathNameByHandleW(p R1, p R5, i 1024, i 0) i .r0"
      ${If} $0 > 0
      ${AndIf} $0 < 1024
        System::Call "*$R5(&w1024 .r2)"
        StrCpy $3 $2 4
        ${If} $3 == "\\?\"
          StrCpy $2 $2 "" 4
        ${EndIf}
        StrCpy ${OUTVAR} $2
      ${EndIf}
      System::Free $R5
    ${EndIf}
    System::Call "kernel32::CloseHandle(p R1)"
  ${EndIf}
  StrCpy $R1 0
!macroend

; Emits one stage line to the install log (DetailPrint). Deliberately no
; file logging: the installer is elevated for AllUsers installs, and an
; elevated process must never append to a predictable $TEMP path before
; trust validation. The farthest stage line reached names the failing
; assertion in the install log window.
!macro CCS_LOG_STAGE STAGE_TEXT
  DetailPrint "${STAGE_TEXT}"
!macroend

; GetFileAttributesW with the Win32 error captured in the same System call
; (`?e` option pushes GetLastError onto the stack at procedure end), instead
; of a separate GetLastError call whose result earlier NSIS activity may have
; overwritten. Leaves attributes in $0 and the Win32 error in $1.
!macro CCS_GET_FILE_ATTRS TARGET_PATH
  StrCpy $R0 "${TARGET_PATH}"
  System::Call "kernel32::GetFileAttributesW(w R0) i .r0 ?e"
  Pop $1
!macroend

!macro CCS_FAIL FAIL_MODE MSG
  !insertmacro CCS_LOG_STAGE "stage failed: ${MSG}"
  !insertmacro CCS_CLOSE_HANDLE $R1
  !if "${FAIL_MODE}" == "page"
    DetailPrint "${MSG}"
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
      !insertmacro WriteErrorToConsole "${MSG}$\n"
    ${Else}
      MessageBox MB_ICONSTOP "${MSG}"
    ${EndIf}
    SetErrorLevel 5
    Quit
  !else
    Abort "${MSG}"
  !endif
!macroend

; Stops the uninstaller before it changes anything, says why, and exits 5
; (ERROR_ACCESS_DENIED) so a refusal differs from 740 and from a crash.
!macro CCS_UNINSTALL_REFUSE MSG
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    !insertmacro WriteErrorToConsole "${MSG}$\n"
  ${Else}
    MessageBox MB_ICONSTOP "${MSG}"
  ${EndIf}
  SetErrorLevel 5
  Quit
!macroend

; Opens `TARGET_PATH` with `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS`,
; verifies file vs dir kind, `nNumberOfLinks == 1` for files, zero reparse points,
; and exact normalized `GetFinalPathNameByHandleW` equality before returning the
; live open handle in `$R1`.
!macro CCS_OPEN_HANDLE_AT TARGET_PATH DESIRED_ACCESS EXPECT_DIR FAIL_MODE
  StrCpy $R0 "${TARGET_PATH}"
  StrCpy $R1 0
  System::Call "kernel32::CreateFileW(w R0, i ${DESIRED_ACCESS}, i 7, p 0, i 3, i 0x02200000, p 0) p .R1"
  ${If} $R1 = 0
  ${OrIf} $R1 = -1
    StrCpy $R1 0
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Missing or inaccessible AllUsers path."
  ${EndIf}

  System::Alloc 52
  Pop $R5
  ${If} $R5 = 0
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Out of memory inspecting AllUsers handle."
  ${EndIf}
  System::Call "kernel32::GetFileInformationByHandle(p R1, p R5) i .r0"
  ${If} $0 <> 0
    ; BY_HANDLE_FILE_INFORMATION dwords: 0 attributes, 1-2 creation, 3-4 last
    ; access, 5-6 last write, 7 volume serial, 8-9 file size, 10 link count.
    System::Call "*$R5(i .r1, i, i, i, i, i, i, i, i, i, i .r2)"
  ${EndIf}
  System::Free $R5
  ${If} $0 = 0
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Failed reading handle metadata for AllUsers path."
  ${EndIf}

  IntOp $3 $1 & 0x0400
  ${If} $3 <> 0
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing reparse point during AllUsers install."
  ${EndIf}

  IntOp $3 $1 & 0x0010
  !if "${EXPECT_DIR}" == "1"
    ${If} $3 = 0
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Expected directory at AllUsers path."
    ${EndIf}
  !else
    ${If} $3 <> 0
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Expected regular file at AllUsers path."
    ${EndIf}
    ${If} $2 <> 1
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing multiply hardlinked target in AllUsers path."
    ${EndIf}
  !endif

  System::Alloc 2048
  Pop $R5
  ${If} $R5 = 0
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Out of memory verifying final path."
  ${EndIf}
  System::Call "kernel32::GetFinalPathNameByHandleW(p R1, p R5, i 1024, i 0) i .r0"
  ${If} $0 > 0
  ${AndIf} $0 < 1024
    System::Call "*$R5(&w1024 .r2)"
  ${Else}
    StrCpy $2 ""
  ${EndIf}
  System::Free $R5
  ${If} $2 == ""
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Failed verifying normalized path on AllUsers handle."
  ${EndIf}
  StrCpy $3 $2 4
  ${If} $3 == "\\?\"
    StrCpy $2 $2 "" 4
  ${EndIf}
  ${If} $2 != "$R0"
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing redirected or renamed AllUsers path."
  ${EndIf}
!macroend

; Function form of the handle-security check: returns a reason code in $0
; (0 = ok) instead of aborting inline, so failure handling stays at the
; call site and this body exists exactly once. Inputs travel through named
; vars set by CCS_ASSERT_HANDLE_SECURITY: $CCSCheckOwner,
; $CCSCheckProtected, $CCSCheckRootAppend, $CCSCheckStrictSids,
; $CCSCheckFailMode ("section" or "page"). Uses kernel comparisons only.
Function CCS_HandleSecurityCheck
  StrCpy $R2 0
  StrCpy $R3 0
  StrCpy $R4 0
  System::Call "advapi32::GetSecurityInfo(p R1, i 1, i 5, *p .R2, p 0, *p .R3, p 0, *p .R4) i .r0"
  IntCmp $0 0 +2
  Goto CCS_SecFailInfo
  StrCmp $R2 0 CCS_SecFailInfo
  StrCmp $R3 0 CCS_SecFailInfo
  StrCmp $R4 0 CCS_SecFailInfo
  StrCmp $CCSCheckProtected "1" CCS_SecDoProtected
  Goto CCS_SecSkipProtected
CCS_SecDoProtected:
  System::Alloc 4
  Pop $R5
  StrCmp $R5 0 CCS_SecFailAllocFlags
  System::Call "advapi32::GetSecurityDescriptorControl(p R4, p R5, *i .r0) i .r1"
  System::Call "*$R5(&i2 .r2)"
  System::Free $R5
  IntCmp $1 0 CCS_SecFailDescControl
  IntOp $2 $2 & 0x1000
  IntCmp $2 0x1000 CCS_SecSkipProtected
  Goto CCS_SecFailUnprotected
CCS_SecSkipProtected:
  StrCmp $CCSCheckOwner "1" CCS_SecDoOwner
  Goto CCS_SecSkipOwner
CCS_SecDoOwner:
  StrCpy $R5 0
  System::Call "advapi32::ConvertSidToStringSidW(p R2, *p .R5) i .r0"
  IntCmp $0 0 CCS_SecFailOwnerDecode
  Goto CCS_SecOwnerOk
CCS_SecOwnerOk:
  StrCmp $R5 0 CCS_SecFailOwnerDecode
  ; Bounded copy: the SID string is LocalFree-owned and shorter than any
  ; fixed read, so measure it and copy exactly that many wide chars plus
  ; the terminator into our own buffer before reading or freeing.
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p R5) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p R5)"
    Goto CCS_SecFailOwnerDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p R5, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p R5)"
  StrCmp $6 "S-1-5-18" CCS_SecSkipOwner
  StrCmp $6 "S-1-5-32-544" CCS_SecSkipOwner
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" CCS_SecSkipOwner
  Goto CCS_SecFailOwnerUntrusted
CCS_SecSkipOwner:
  System::Alloc 12
  Pop $R5
  StrCmp $R5 0 CCS_SecFailAllocAcl
  System::Call "advapi32::GetAclInformation(p R3, p R5, i 12, i 2) i .r0"
  Push $R7
  StrCpy $R7 $0
  ${If} $R7 <> 0
    System::Call "*$R5(i .r8, i, i)"
  ${EndIf}
  System::Free $R5
  ${If} $R7 == 0
    Pop $R7
    Goto CCS_SecFailAclInfo
  ${EndIf}
  Pop $R7
  StrCmp $CCSCheckRootAppend "1" CCS_SecRootMask
  StrCpy $R6 0x520D0156
  Goto CCS_SecMaskDone
CCS_SecRootMask:
  StrCpy $R6 0x520D0152
CCS_SecMaskDone:
  StrCpy $7 0
CCS_SecAceLoop:
  IntCmp $7 $8 CCS_SecDone
  StrCpy $R5 0
  System::Call "advapi32::GetAce(p R3, i r7, *p .R5) i .r0"
  IntCmp $0 0 CCS_SecFailGetAce
  Goto CCS_SecAceOk
CCS_SecAceOk:
  StrCmp $R5 0 CCS_SecFailGetAce
  System::Call "*$R5(&i1 .r1, &i1 .r2, &i2 .r3, i .r4)"
  IntOp $3 $3 & 0xFFFF
  IntOp $5 $2 & 0x08
  IntCmp $5 0 CCS_SecAppliesHere
  Goto CCS_SecAceNext
CCS_SecAppliesHere:
  IntCmp $1 1 CCS_SecAceNext
  IntCmp $1 0 CCS_SecAceCheck
  Goto CCS_SecFailAceType
CCS_SecAceCheck:
  IntCmp $3 12 CCS_SecAceSidOk CCS_SecFailAceTruncated
  Goto CCS_SecAceSidOk
CCS_SecAceSidOk:
  IntOp $5 $R5 + 8
  System::Call "advapi32::IsValidSid(p r5) i .r0"
  IntCmp $0 0 CCS_SecFailAceSid
  Goto CCS_SecAceBody
CCS_SecAceBody:
  StrCmp $CCSCheckStrictSids "1" CCS_SecStrictBody
  IntOp $0 $4 & $R6
  IntCmp $0 0 CCS_SecAceNext
  StrCpy $3 0
  System::Call "advapi32::ConvertSidToStringSidW(p r5, *p .r3) i .r0"
  IntCmp $0 0 CCS_SecFailAceSidDecode
  Goto CCS_SecAceSidDecoded
CCS_SecAceSidDecoded:
  StrCmp $3 0 CCS_SecFailAceSidDecode
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p r3) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p r3)"
    Goto CCS_SecFailAceSidDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p r3, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p r3)"
  StrCmp $6 "S-1-5-18" CCS_SecAceNext
  StrCmp $6 "S-1-5-32-544" CCS_SecAceNext
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" CCS_SecAceNext
  Goto CCS_SecFailWritableSid
CCS_SecStrictBody:
  StrCpy $3 0
  System::Call "advapi32::ConvertSidToStringSidW(p r5, *p .r3) i .r0"
  IntCmp $0 0 CCS_SecFailAceSidDecode
  Goto CCS_SecStrictDecoded
CCS_SecStrictDecoded:
  StrCmp $3 0 CCS_SecFailAceSidDecode
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p r3) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p r3)"
    Goto CCS_SecFailAceSidDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p r3, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p r3)"
  IntOp $0 $4 & $R6
  IntCmp $0 0 CCS_SecStrictAllowed
  StrCmp $6 "S-1-5-18" CCS_SecWritableOk
  StrCmp $6 "S-1-5-32-544" CCS_SecWritableOk
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" CCS_SecWritableOk
  Goto CCS_SecFailWritableSid
CCS_SecWritableOk:
CCS_SecStrictAllowed:
  StrCmp $6 "S-1-5-18" CCS_SecAceNext
  StrCmp $6 "S-1-5-32-544" CCS_SecAceNext
  StrCmp $6 "S-1-5-32-545" CCS_SecAceNext
  StrCmp $6 "S-1-15-2-1" CCS_SecAceNext
  StrCmp $6 "S-1-15-2-2" CCS_SecAceNext
  Goto CCS_SecFailAceSidUnexpected
CCS_SecAceNext:
  IntOp $7 $7 + 1
  Goto CCS_SecAceLoop
CCS_SecDone:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 0
  Return

CCS_SecFailInfo:
  StrCmp $R4 0 CCS_SecRetInfo
  System::Call "kernel32::LocalFree(p R4)"
CCS_SecRetInfo:
  StrCpy $0 1
  Return

CCS_SecFailAllocFlags:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 2
  Return

CCS_SecFailDescControl:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 3
  Return

CCS_SecFailUnprotected:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 4
  Return

CCS_SecFailOwnerDecode:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 5
  Return

CCS_SecFailOwnerUntrusted:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 6
  Return

CCS_SecFailAllocAcl:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 7
  Return

CCS_SecFailAclInfo:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 8
  Return

CCS_SecFailGetAce:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 9
  Return

CCS_SecFailAceType:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 10
  Return

CCS_SecFailAceTruncated:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 11
  Return

CCS_SecFailAceSid:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 12
  Return

CCS_SecFailAceSidDecode:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 13
  Return

CCS_SecFailWritableSid:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 14
  Return

CCS_SecFailAceSidUnexpected:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 15
  Return
FunctionEnd

Function un.CCS_HandleSecurityCheck
  StrCpy $R2 0
  StrCpy $R3 0
  StrCpy $R4 0
  System::Call "advapi32::GetSecurityInfo(p R1, i 1, i 5, *p .R2, p 0, *p .R3, p 0, *p .R4) i .r0"
  IntCmp $0 0 +2
  Goto un.CCS_SecFailInfo
  StrCmp $R2 0 un.CCS_SecFailInfo
  StrCmp $R3 0 un.CCS_SecFailInfo
  StrCmp $R4 0 un.CCS_SecFailInfo
  StrCmp $CCSCheckProtected "1" un.CCS_SecDoProtected
  Goto un.CCS_SecSkipProtected
un.CCS_SecDoProtected:
  System::Alloc 4
  Pop $R5
  StrCmp $R5 0 un.CCS_SecFailAllocFlags
  System::Call "advapi32::GetSecurityDescriptorControl(p R4, p R5, *i .r0) i .r1"
  System::Call "*$R5(&i2 .r2)"
  System::Free $R5
  IntCmp $1 0 un.CCS_SecFailDescControl
  IntOp $2 $2 & 0x1000
  IntCmp $2 0x1000 un.CCS_SecSkipProtected
  Goto un.CCS_SecFailUnprotected
un.CCS_SecSkipProtected:
  StrCmp $CCSCheckOwner "1" un.CCS_SecDoOwner
  Goto un.CCS_SecSkipOwner
un.CCS_SecDoOwner:
  StrCpy $R5 0
  System::Call "advapi32::ConvertSidToStringSidW(p R2, *p .R5) i .r0"
  IntCmp $0 0 un.CCS_SecFailOwnerDecode
  Goto un.CCS_SecOwnerOk
un.CCS_SecOwnerOk:
  StrCmp $R5 0 un.CCS_SecFailOwnerDecode
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p R5) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p R5)"
    Goto un.CCS_SecFailOwnerDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p R5, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p R5)"
  StrCmp $6 "S-1-5-18" un.CCS_SecSkipOwner
  StrCmp $6 "S-1-5-32-544" un.CCS_SecSkipOwner
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" un.CCS_SecSkipOwner
  Goto un.CCS_SecFailOwnerUntrusted
un.CCS_SecSkipOwner:
  System::Alloc 12
  Pop $R5
  StrCmp $R5 0 un.CCS_SecFailAllocAcl
  System::Call "advapi32::GetAclInformation(p R3, p R5, i 12, i 2) i .r0"
  Push $R7
  StrCpy $R7 $0
  ${If} $R7 <> 0
    System::Call "*$R5(i .r8, i, i)"
  ${EndIf}
  System::Free $R5
  ${If} $R7 == 0
    Pop $R7
    Goto un.CCS_SecFailAclInfo
  ${EndIf}
  Pop $R7
  StrCmp $CCSCheckRootAppend "1" un.CCS_SecRootMask
  StrCpy $R6 0x520D0156
  Goto un.CCS_SecMaskDone
un.CCS_SecRootMask:
  StrCpy $R6 0x520D0152
un.CCS_SecMaskDone:
  StrCpy $7 0
un.CCS_SecAceLoop:
  IntCmp $7 $8 un.CCS_SecDone
  StrCpy $R5 0
  System::Call "advapi32::GetAce(p R3, i r7, *p .R5) i .r0"
  IntCmp $0 0 un.CCS_SecFailGetAce
  Goto un.CCS_SecAceOk
un.CCS_SecAceOk:
  StrCmp $R5 0 un.CCS_SecFailGetAce
  System::Call "*$R5(&i1 .r1, &i1 .r2, &i2 .r3, i .r4)"
  IntOp $3 $3 & 0xFFFF
  IntOp $5 $2 & 0x08
  IntCmp $5 0 un.CCS_SecAppliesHere
  Goto un.CCS_SecAceNext
un.CCS_SecAppliesHere:
  IntCmp $1 1 un.CCS_SecAceNext
  IntCmp $1 0 un.CCS_SecAceCheck
  Goto un.CCS_SecFailAceType
un.CCS_SecAceCheck:
  IntCmp $3 12 un.CCS_SecAceSidOk un.CCS_SecFailAceTruncated
  Goto un.CCS_SecAceSidOk
un.CCS_SecAceSidOk:
  IntOp $5 $R5 + 8
  System::Call "advapi32::IsValidSid(p r5) i .r0"
  IntCmp $0 0 un.CCS_SecFailAceSid
  Goto un.CCS_SecAceBody
un.CCS_SecAceBody:
  StrCmp $CCSCheckStrictSids "1" un.CCS_SecStrictBody
  IntOp $0 $4 & $R6
  IntCmp $0 0 un.CCS_SecAceNext
  StrCpy $3 0
  System::Call "advapi32::ConvertSidToStringSidW(p r5, *p .r3) i .r0"
  IntCmp $0 0 un.CCS_SecFailAceSidDecode
  Goto un.CCS_SecAceSidDecoded
un.CCS_SecAceSidDecoded:
  StrCmp $3 0 un.CCS_SecFailAceSidDecode
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p r3) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p r3)"
    Goto un.CCS_SecFailAceSidDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p r3, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p r3)"
  StrCmp $6 "S-1-5-18" un.CCS_SecAceNext
  StrCmp $6 "S-1-5-32-544" un.CCS_SecAceNext
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" un.CCS_SecAceNext
  Goto un.CCS_SecFailWritableSid
un.CCS_SecStrictBody:
  StrCpy $3 0
  System::Call "advapi32::ConvertSidToStringSidW(p r5, *p .r3) i .r0"
  IntCmp $0 0 un.CCS_SecFailAceSidDecode
  Goto un.CCS_SecStrictDecoded
un.CCS_SecStrictDecoded:
  StrCmp $3 0 un.CCS_SecFailAceSidDecode
  Push $R7
  Push $R8
  System::Call "kernel32::lstrlenW(p r3) i .R7"
  IntOp $R7 $R7 + 1
  IntCmp $R7 1024 +2 +2
  StrCpy $R7 1024
  System::Alloc 4096
  Pop $R8
  ${If} $R8 = 0
    Pop $R8
    Pop $R7
    System::Call "kernel32::LocalFree(p r3)"
    Goto un.CCS_SecFailAceSidDecode
  ${EndIf}
  System::Call "kernel32::lstrcpynW(p R8, p r3, i R7) i .r0"
  System::Call "*$R8(&w1024 .r6)"
  System::Free $R8
  Pop $R8
  Pop $R7
  System::Call "kernel32::LocalFree(p r3)"
  IntOp $0 $4 & $R6
  IntCmp $0 0 un.CCS_SecStrictAllowed
  StrCmp $6 "S-1-5-18" un.CCS_SecWritableOk
  StrCmp $6 "S-1-5-32-544" un.CCS_SecWritableOk
  StrCmp $6 "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" un.CCS_SecWritableOk
  Goto un.CCS_SecFailWritableSid
un.CCS_SecWritableOk:
un.CCS_SecStrictAllowed:
  StrCmp $6 "S-1-5-18" un.CCS_SecAceNext
  StrCmp $6 "S-1-5-32-544" un.CCS_SecAceNext
  StrCmp $6 "S-1-5-32-545" un.CCS_SecAceNext
  StrCmp $6 "S-1-15-2-1" un.CCS_SecAceNext
  StrCmp $6 "S-1-15-2-2" un.CCS_SecAceNext
  Goto un.CCS_SecFailAceSidUnexpected
un.CCS_SecAceNext:
  IntOp $7 $7 + 1
  Goto un.CCS_SecAceLoop
un.CCS_SecDone:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 0
  Return

un.CCS_SecFailInfo:
  StrCmp $R4 0 un.CCS_SecRetInfo
  System::Call "kernel32::LocalFree(p R4)"
un.CCS_SecRetInfo:
  StrCpy $0 1
  Return

un.CCS_SecFailAllocFlags:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 2
  Return

un.CCS_SecFailDescControl:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 3
  Return

un.CCS_SecFailUnprotected:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 4
  Return

un.CCS_SecFailOwnerDecode:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 5
  Return

un.CCS_SecFailOwnerUntrusted:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 6
  Return

un.CCS_SecFailAllocAcl:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 7
  Return

un.CCS_SecFailAclInfo:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 8
  Return

un.CCS_SecFailGetAce:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 9
  Return

un.CCS_SecFailAceType:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 10
  Return

un.CCS_SecFailAceTruncated:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 11
  Return

un.CCS_SecFailAceSid:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 12
  Return

un.CCS_SecFailAceSidDecode:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 13
  Return

un.CCS_SecFailWritableSid:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 14
  Return

un.CCS_SecFailAceSidUnexpected:
  System::Call "kernel32::LocalFree(p R4)"
  StrCpy $0 15
  Return
FunctionEnd

; Thin macro preserving every legacy call site: sets the named inputs,
; calls the function once, and maps the reason code back to the exact
; legacy refusal message through CCS_FAIL.
!macro CCS_ASSERT_HANDLE_SECURITY CHECK_OWNER REQUIRE_PROTECTED ALLOW_ROOT_APPEND CHECK_STRICT_SIDS FAIL_MODE LABELSUFFIX
  StrCpy $CCSCheckOwner "${CHECK_OWNER}"
  StrCpy $CCSCheckProtected "${REQUIRE_PROTECTED}"
  StrCpy $CCSCheckRootAppend "${ALLOW_ROOT_APPEND}"
  StrCpy $CCSCheckStrictSids "${CHECK_STRICT_SIDS}"
  StrCpy $CCSCheckFailMode "${FAIL_MODE}"
  !ifdef __UNINSTALL__
    Call un.CCS_HandleSecurityCheck
  !else
    Call CCS_HandleSecurityCheck
  !endif
  ; Dispatch on the reason code with a LogicLib chain, not a relative
  ; jump over the fail blocks: CCS_FAIL expands to several instructions,
  ; so a counted jump lands at the wrong block whenever its size changes
  ; and a passing check (code 0) would abort inside a failure block.
  ${If} $0 != 0
    ${If} $0 == 1
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Failed reading owner or DACL from verified AllUsers handle."
    ${ElseIf} $0 == 2
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Out of memory reading DACL control flags."
    ${ElseIf} $0 == 3
      !insertmacro CCS_FAIL "${FAIL_MODE}" "GetSecurityDescriptorControl failed on verified handle."
    ${ElseIf} $0 == 4
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing unprotected DACL on AllUsers target."
    ${ElseIf} $0 == 5
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Could not decode owner SID from verified handle."
    ${ElseIf} $0 == 6
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Untrusted owner SID during AllUsers install."
    ${ElseIf} $0 == 7
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Out of memory reading ACE size information."
    ${ElseIf} $0 == 8
      !insertmacro CCS_FAIL "${FAIL_MODE}" "GetAclInformation failed on verified handle."
    ${ElseIf} $0 == 9
      !insertmacro CCS_FAIL "${FAIL_MODE}" "GetAce failed on verified handle."
    ${ElseIf} $0 == 10
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing unexpected ACE type on AllUsers target."
    ${ElseIf} $0 == 11
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing truncated ACE on AllUsers target."
    ${ElseIf} $0 == 12
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing invalid ACE SID on AllUsers target."
    ${ElseIf} $0 == 13
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Could not decode ACE SID on verified handle."
    ${ElseIf} $0 == 14
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Untrusted writable ACE SID during AllUsers install."
    ${Else}
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Unexpected explicit ACE SID on AllUsers target."
    ${EndIf}
  ${EndIf}
!macroend

!macro CCS_VALIDATE_ROOT_AND_ANCESTORS FAIL_MODE
  StrCpy $R9 "$PROGRAMFILES64" 3
  !insertmacro CCS_OPEN_HANDLE_AT "$R9" 0x00020080 1 "${FAIL_MODE}"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 1 0 "${FAIL_MODE}" Ace1)
  !insertmacro CCS_CLOSE_HANDLE $R1

  !insertmacro CCS_OPEN_HANDLE_AT "$PROGRAMFILES64" 0x00020080 1 "${FAIL_MODE}"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 0 "${FAIL_MODE}" Ace2)
  !insertmacro CCS_CLOSE_HANDLE $R1
!macroend

; The install directory itself must have a protected DACL. What lies inside may
; still carry inherited entries, as an install that was cut short leaves it:
; they come from that directory, and every entry is checked here either way.
!macro CCS_VALIDATE_PREEXISTING_SUBTREE ROOT_DIR RECURSE_LICENSES FAIL_MODE
  ClearErrors
  FindFirst $R7 $R8 "${ROOT_DIR}\*.*"
  ${IfNot} ${Errors}
  ${AndIf} $R7 != ""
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
          !insertmacro CCS_FAIL "${FAIL_MODE}" "Inaccessible preexisting entry in AllUsers target."
        ${EndIf}
        IntOp $1 $0 & 0x0010
        !if "${RECURSE_LICENSES}" == "1"
          ${If} $R8 == "licenses"
            ${If} $1 = 0
              FindClose $R7
              !insertmacro CCS_FAIL "${FAIL_MODE}" "Unexpected non-directory licenses entry in AllUsers target."
            ${EndIf}
            !insertmacro CCS_OPEN_HANDLE_AT "${ROOT_DIR}\$R8" 0x00020080 1 "${FAIL_MODE}"
            !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 1 "${FAIL_MODE}" Ace3)
            !insertmacro CCS_CLOSE_HANDLE $R1
          ${ElseIf} $1 <> 0
            FindClose $R7
            !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing untrusted subdirectory in AllUsers target."
          ${Else}
            !insertmacro CCS_OPEN_HANDLE_AT "${ROOT_DIR}\$R8" 0x00020080 0 "${FAIL_MODE}"
            !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 1 "${FAIL_MODE}" Ace4)
            !insertmacro CCS_CLOSE_HANDLE $R1
          ${EndIf}
        !else
          ${If} $1 <> 0
            FindClose $R7
            !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing unexpected subdirectory in AllUsers licenses."
          ${EndIf}
          !insertmacro CCS_OPEN_HANDLE_AT "${ROOT_DIR}\$R8" 0x00020080 0 "${FAIL_MODE}"
          !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 1 "${FAIL_MODE}" Ace5)
          !insertmacro CCS_CLOSE_HANDLE $R1
        !endif
      ${EndIf}
      FindNext $R7 $R8
    ${Loop}
    FindClose $R7
  ${EndIf}
!macroend

; Present from an all-users uninstall until the next restart, because its keys
; are volatile. Until then Windows still has to delete uninstall.exe by that
; name, so a new install would lose its uninstaller at the restart.
!define CCS_RESTART_KEY "Software\cleancodeshit-restart-pending"

; Leaves $0 at 0 when the volatile marker is in place. 0x80000002 is HKLM, the
; third number asks for a volatile key and 0x20106 is KEY_WRITE in the 64-bit view.
!macro CCS_MARK_RESTART_PENDING
  System::Call "advapi32::RegCreateKeyExW(p 0x80000002, w '${CCS_RESTART_KEY}', i 0, p 0, i 1, i 0x20106, p 0, *p .r1, *i .r2) i .r0"
  ${If} $0 = 0
    System::Call "advapi32::RegCloseKey(p r1)"
    ClearErrors
    WriteRegStr HKLM "${CCS_RESTART_KEY}" "UninstallPending" "1"
    ${If} ${Errors}
      StrCpy $0 1
    ${EndIf}
  ${EndIf}
!macroend

!macro CCS_REFUSE_PENDING_RESTART FAIL_MODE
  ReadRegStr $R0 HKLM "${CCS_RESTART_KEY}" "UninstallPending"
  ${If} $R0 == "1"
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Restart Windows to finish removing the earlier install, then run this installer again."
  ${EndIf}
!macroend

; The stock maintenance page can run the previous uninstaller, which inherits
; this environment. Its plug-ins must not go to the user's own TEMP while it is
; elevated, and it must leave uninstall.exe for the install that follows.
!macro CCS_PREPARE_CHILD_UNINSTALLER
  ${If} $CCSInstallerElevated == "1"
    System::Call "kernel32::SetEnvironmentVariableW(w 'TEMP', w '$WINDIR\Temp')"
    System::Call "kernel32::SetEnvironmentVariableW(w 'TMP', w '$WINDIR\Temp')"
    System::Call "kernel32::SetEnvironmentVariableW(w 'CCS_INSTALL_FOLLOWS', w '1')"
  ${EndIf}
!macroend

; Verifies that an existing AllUsers target tree is already fully trusted
; (never runs ACL resets or elevated migrations on an untrusted existing tree).
!macro CCS_VALIDATE_EXISTING_TREE FAIL_MODE
  !insertmacro CCS_OPEN_HANDLE_AT "$INSTDIR" 0x00020080 1 "${FAIL_MODE}"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 1 0 1 "${FAIL_MODE}" Ace6)
  !insertmacro CCS_CLOSE_HANDLE $R1

  !insertmacro CCS_VALIDATE_PREEXISTING_SUBTREE "$INSTDIR" 1 "${FAIL_MODE}"
  !insertmacro CCS_GET_FILE_ATTRS "$INSTDIR\licenses"
  ${If} $0 <> -1
    !insertmacro CCS_VALIDATE_PREEXISTING_SUBTREE "$INSTDIR\licenses" 0 "${FAIL_MODE}"
  ${ElseIf} $1 <> 2
  ${AndIf} $1 <> 3
    !insertmacro CCS_FAIL "${FAIL_MODE}" "Inaccessible licenses directory in AllUsers target."
  ${EndIf}
!macroend

; Creates `DIR_PATH` atomically with Administrators ownership and protected DACL
; (zero writable intermediate window), then verifies via opened handle.
!macro CCS_CREATE_PROTECTED_DIR DIR_PATH
  StrCpy $R0 "${DIR_PATH}"
  StrCpy $R2 0
  System::Call "advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w '${CCS_DIR_SDDL}', i 1, *p .R2, p 0) i .r0"
  ${If} $0 = 0
  ${OrIf} $R2 = 0
    Abort "Failed creating AllUsers security descriptor."
  ${EndIf}
  System::Call "*(i 12, p R2, i 0) p .R3"
  ${If} $R3 = 0
    System::Call "kernel32::LocalFree(p R2)"
    Abort "Failed allocating SECURITY_ATTRIBUTES for AllUsers directory."
  ${EndIf}
  System::Call "kernel32::CreateDirectoryW(w R0, p R3) i .r0"
  System::Free $R3
  System::Call "kernel32::LocalFree(p R2)"
  ${If} $0 = 0
    Abort "Could not create protected AllUsers install directory."
  ${EndIf}

  !insertmacro CCS_OPEN_HANDLE_AT "${DIR_PATH}" 0x00020080 1 "section"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 1 0 1 "section" Ace7)
  !insertmacro CCS_CLOSE_HANDLE $R1
!macroend

; Opens `TARGET_PATH` directly by handle (`!reparse`, `nlink == 1`, exact
; normalized final path), verifies no unsafe/non-admin writable ACE exists, and
; atomically applies `O:BAD:P(...)` via `SetSecurityInfo` before re-verifying.
!macro CCS_HARDEN_VERIFIED_HANDLE TARGET_PATH EXPECT_DIR
  !insertmacro CCS_OPEN_HANDLE_AT "${TARGET_PATH}" 0x000E0080 ${EXPECT_DIR} "section"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 0 0 0 1 "section" Ace8)

  StrCpy $R2 0
  !if "${EXPECT_DIR}" == "1"
    System::Call "advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w '${CCS_DIR_SDDL}', i 1, *p .R2, p 0) i .r0"
  !else
    System::Call "advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w '${CCS_FILE_SDDL}', i 1, *p .R2, p 0) i .r0"
  !endif
  ${If} $0 = 0
  ${OrIf} $R2 = 0
    !insertmacro CCS_FAIL "section" "Failed preparing final AllUsers security descriptor."
  ${EndIf}

  StrCpy $R3 0
  StrCpy $R5 0
  StrCpy $4 0
  System::Call "advapi32::GetSecurityDescriptorOwner(p R2, *p .R3, *i .r1) i .r0"
  ${If} $0 <> 0
    System::Call "advapi32::GetSecurityDescriptorDacl(p R2, *i .r4, *p .R5, *i .r1) i .r0"
  ${EndIf}
  ${If} $0 = 0
  ${OrIf} $4 = 0
  ${OrIf} $R3 = 0
  ${OrIf} $R5 = 0
    System::Call "kernel32::LocalFree(p R2)"
    !insertmacro CCS_FAIL "section" "Invalid final AllUsers security descriptor."
  ${EndIf}

  IntOp $0 0x80000000 | 5
  System::Call "advapi32::SetSecurityInfo(p R1, i 1, i r0, p R3, p 0, p R5, p 0) i .r1"
  System::Call "kernel32::LocalFree(p R2)"
  ${If} $1 <> 0
    !insertmacro CCS_FAIL "section" "SetSecurityInfo failed locking AllUsers handle."
  ${EndIf}

  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 1 0 1 "section" Ace9)
  !insertmacro CCS_CLOSE_HANDLE $R1
!macroend

!macro CCS_ENSURE_AND_HARDEN_DIR DIR_PATH
  !insertmacro CCS_GET_FILE_ATTRS "${DIR_PATH}"
  ${If} $0 = -1
  ${AndIf} $1 <> 2
  ${AndIf} $1 <> 3
    Abort "Refusing inaccessible AllUsers directory."
  ${EndIf}
  ${If} $0 = -1
    !insertmacro CCS_CREATE_PROTECTED_DIR "${DIR_PATH}"
  ${Else}
    !insertmacro CCS_HARDEN_VERIFIED_HANDLE "${DIR_PATH}" 1
  ${EndIf}
!macroend

!macro CCS_HARDEN_IF_PRESENT FILE_PATH
  !insertmacro CCS_GET_FILE_ATTRS "${FILE_PATH}"
  ${If} $0 <> -1
    !insertmacro CCS_HARDEN_VERIFIED_HANDLE "${FILE_PATH}" 0
  ${ElseIf} $1 <> 2
  ${AndIf} $1 <> 3
    Abort "Refusing inaccessible AllUsers file."
  ${EndIf}
!macroend

; Reads the process token elevation (TokenElevation, class 20) into
; $CCSInstallerElevated ("1" elevated, "0" not). Failures leave the
; fail-closed default "1". The pseudo-handle from GetCurrentProcess is
; never closed; only the duplicated process token handle is.
!macro CCS_DETECT_ELEVATION
  StrCpy $CCSInstallerElevated "1"
  System::Alloc 4
  Pop $R5
  ${If} $R5 <> 0
    System::Call "kernel32::GetCurrentProcess() p .R6"
    System::Call "advapi32::OpenProcessToken(p R6, i 0x8, *p .R7) i .r0"
    ${If} $0 <> 0
      System::Call "advapi32::GetTokenInformation(p R7, i 20, p R5, i 4, *i .r1) i .r0"
      ${If} $0 <> 0
        System::Call "*$R5(i .r0)"
        ${If} $0 <> 0
          StrCpy $CCSInstallerElevated "1"
        ${Else}
          StrCpy $CCSInstallerElevated "0"
        ${EndIf}
      ${EndIf}
      System::Call "kernel32::CloseHandle(p R7)"
    ${EndIf}
    System::Free $R5
  ${EndIf}
!macroend

; Relaunch choice (interactive only; silent never relaunches): launch the
; elevated copy without waiting and quit this parent with exit 0 right
; after a successful launch, letting the elevated child own the result.
; NSIS cannot reliably return the waited child exit code, so no
; exit-code propagation is attempted from the parent. APPEND_D=1 also
; re-appends /D=$INSTDIR last (the /D= value NSIS took from the original
; command line is not part of $CMDLINE). On launch failure this falls
; through with ${Errors} set and the window brought back, for the caller
; to report and Abort.
!macro CCS_RELAUNCH_ELEVATED APPEND_D
  ${GetParameters} $R8
  StrCpy $R8 "$R8 /AllUsers /CCSReloaded"
  !if "${APPEND_D}" == "1"
    ${If} $INSTDIR != "${PLACEHOLDER_INSTALL_DIR}"
      StrCpy $R8 "$R8 /D=$INSTDIR"
    ${EndIf}
  !endif
  HideWindow
  ClearErrors
  ExecShell "runas" "$EXEPATH" "$R8" SW_SHOW
  ${If} ${Errors}
    BringToFront
  ${Else}
    Quit
  ${EndIf}
!macroend

; Runs at the very top of .onInit (after only command-line flag parsing, so
; it reads no registry): detect elevation, refuse an explicit /CurrentUser
; install from an elevated process before MULTIUSER_INIT, pages, stock
; maintenance or extraction can touch anything, and restart elevated for
; installs that are clearly headed for AllUsers mode (explicit /AllUsers,
; or an automated silent/passive/update run whose recorded install mode is
; per-machine). Interactive mode-page choices are handled separately by
; CCS_ModePageLeave in the template.
; The installer never downloads or runs a WebView2 bootstrapper (the bundle
; sets webviewInstallMode to skip). Require the Evergreen runtime up front,
; detected through all documented EdgeUpdate client registration keys
; (machine WOW6432Node, machine 64-bit view, and per-user HKCU; pv must be
; non-empty and not 0.0.0.0), before any elevation request or write.
!macro CCS_REQUIRE_WEBVIEW2_RUNTIME
  StrCpy $R1 "0"
  ReadRegStr $R0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
  ${If} $R0 != ""
  ${AndIf} $R0 != "0.0.0.0"
    StrCpy $R1 "1"
  ${EndIf}
  ${If} $R1 == "0"
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
    ${If} $R0 != ""
    ${AndIf} $R0 != "0.0.0.0"
      StrCpy $R1 "1"
    ${EndIf}
  ${EndIf}
  ${If} $R1 == "0"
    ReadRegStr $R0 HKCU "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" "pv"
    ${If} $R0 != ""
    ${AndIf} $R0 != "0.0.0.0"
      StrCpy $R1 "1"
    ${EndIf}
  ${EndIf}
  ${If} $R1 == "0"
    !insertmacro CCS_LOG_STAGE "stage oninit: Microsoft Edge WebView2 Runtime not found"
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
      !insertmacro WriteErrorToConsole "Clean Code Shit needs the Microsoft Edge WebView2 Runtime. Install it from Microsoft, then run this installer again. https://developer.microsoft.com/en-us/microsoft-edge/webview2/$\n"
    ${Else}
      MessageBox MB_ICONSTOP "Clean Code Shit needs the Microsoft Edge WebView2 Runtime. Install it from Microsoft, then run this installer again.$\r$\nhttps://developer.microsoft.com/en-us/microsoft-edge/webview2/"
    ${EndIf}
    Abort
  ${EndIf}
!macroend

!macro NSIS_HOOK_ONINIT_EARLY
  ; Correct registry view (64-bit on x64/arm64) before any HKLM read below.
  !insertmacro SetContext
  !insertmacro CCS_DETECT_ELEVATION
  ; Silent gate first: an unelevated silent run headed for AllUsers exits
  ; 740 before the WebView2 preflight, having changed nothing outside its own
  ; temporary plug-in folder. The decision below only reads the command line and,
  ; for automated runs, the registry install-mode values.
  StrCpy $R9 "0"
  ${If} $CCSInstallerElevated != "1"
    ; Not elevated: decide whether this run is headed for AllUsers.
    ClearErrors
    ${GetOptions} $CMDLINE "/AllUsers" $R0
    ${IfNot} ${Errors}
      StrCpy $R9 "1"
    ${EndIf}
    ClearErrors
    ${GetOptions} $CMDLINE "/CurrentUser" $R0
    ${IfNot} ${Errors}
      ; An explicit per-user choice always wins: never relaunch a
      ; /CurrentUser run as AllUsers.
      StrCpy $R9 "current"
    ${EndIf}
    ${If} $R9 == "0"
      ${If} ${Silent}
        StrCpy $R9 "auto"
      ${EndIf}
    ${EndIf}
    ${If} $R9 == "0"
    ${AndIf} $PassiveMode = 1
      StrCpy $R9 "auto"
    ${EndIf}
    ${If} $R9 == "0"
    ${AndIf} $UpdateMode = 1
      StrCpy $R9 "auto"
    ${EndIf}
    ${If} $R9 == "auto"
      ReadRegStr $R8 HKLM "${UNINSTKEY}" "AllUsers"
      ${If} $R8 == "1"
        StrCpy $R9 "1"
      ${Else}
        UserInfo::GetAccountType
        Pop $R8
        ${If} $R8 == "Admin"
        ${OrIf} $R8 == "Power"
          ReadRegStr $R8 HKCU "${UNINSTKEY}" "CurrentUser"
          ${If} $R8 == ""
            ReadRegStr $R8 HKLM "${UNINSTKEY}" "CurrentUser"
            ${If} $R8 == ""
              StrCpy $R9 "1"
            ${EndIf}
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ; Silent runs never relaunch: an unelevated silent AllUsers install
    ; exits 740 (ERROR_ELEVATION_REQUIRED) having written nothing.
    ${If} $R9 == "1"
    ${AndIf} ${Silent}
      !insertmacro WriteErrorToConsole "Silent all-users installs need an elevated caller. Run the installer from an elevated prompt, or use an interactive install.$\n"
      SetErrorLevel 740
      Quit
    ${EndIf}
  ${EndIf}
  !insertmacro CCS_REQUIRE_WEBVIEW2_RUNTIME
  ${If} $CCSInstallerElevated == "1"
    ClearErrors
    ${GetOptions} $CMDLINE "/CurrentUser" $R0
    ${IfNot} ${Errors}
      !insertmacro CCS_LOG_STAGE "stage oninit: refusing elevated CurrentUser install before initialization reads"
      ${If} ${Silent}
      ${OrIf} $PassiveMode = 1
        !insertmacro WriteErrorToConsole "Refusing a per-user install from an elevated installer. Run the installer without administrator rights to install for the current user, or choose All users.$\n"
      ${Else}
        MessageBox MB_ICONSTOP "Refusing a per-user install from an elevated installer.$\r$\nRun the installer without administrator rights to install for the current user, or choose All users."
      ${EndIf}
      Abort
    ${EndIf}
  ${Else}
    ${If} $R9 == "1"
      ClearErrors
      ${GetOptions} $CMDLINE "/CCSReloaded" $R0
      ${IfNot} ${Errors}
        !insertmacro CCS_LOG_STAGE "stage oninit: relaunched installer is still not elevated, refusing AllUsers install"
        ${If} ${Silent}
        ${OrIf} $PassiveMode = 1
          !insertmacro WriteErrorToConsole "The installer was restarted with administrator rights but is still not elevated. Run it again and approve the prompt, or install for the current user.$\n"
        ${Else}
          MessageBox MB_ICONSTOP "The installer was restarted with administrator rights but is still not elevated.$\r$\nRun it again and approve the prompt, or choose the current-user install."
        ${EndIf}
        Abort
      ${EndIf}
      !insertmacro CCS_LOG_STAGE "stage oninit: restarting installer with administrator rights for AllUsers install"
      !insertmacro CCS_RELAUNCH_ELEVATED 1
      ${If} ${Silent}
      ${OrIf} $PassiveMode = 1
        !insertmacro WriteErrorToConsole "Administrator approval was declined or could not be started, so the all-users install cannot continue.$\r$\nRun the installer without administrator rights to install for the current user, or approve the prompt to install for all users.$\n"
      ${Else}
        MessageBox MB_ICONSTOP "Administrator approval was declined or could not be started, so the all-users install cannot continue.$\r$\nRun the installer without administrator rights to install for the current user, or approve the prompt to install for all users."
      ${EndIf}
      Abort
    ${EndIf}
  ${EndIf}
!macroend

; Lowercases the named variable in place via CharLowerBuffW on a copied
; buffer. Used instead of StrFunc's StrCase, whose generated call is not
; available in the uninstaller context. Clobbers $R0-$R5 and $0-$2.
!macro CCS_LOWER_INPLACE VARNAME
  StrLen $R1 ${VARNAME}
  System::Alloc 4096
  Pop $R5
  ${If} $R5 <> 0
    ${If} $R1 > 0
      StrCpy $R0 ${VARNAME}
      System::Call "kernel32::lstrcpyW(p R5, w R0) i .r0"
      System::Call "user32::CharLowerBuffW(p R5, i R1) i .r0"
      System::Call "*$R5(&w1024 .r0)"
      StrCpy ${VARNAME} $0
    ${EndIf}
    System::Free $R5
  ${EndIf}
!macroend

; Runs at the top of un.onInit after SetContext (so the 64-bit registry view
; is active for x86_64/arm64 before any HKLM read) and before
; MULTIUSER_UNINIT or any deletion. Scope comes from this executable's own
; location compared with the registered machine install directory: running
; from there means machine scope, anything else is per-user scope, and no
; flag alone selects machine scope. Machine scope relaunches only the
; verified installed uninstaller elevated; per-user scope never touches
; the machine copy or its registration.
!macro NSIS_HOOK_UNONINIT_ELEVATION
  !insertmacro CCS_DETECT_ELEVATION
  ClearErrors
  ${GetOptions} $CMDLINE "/P" $R0
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}
  StrCpy $CCSOrigInstDir $INSTDIR
  ; The reload marker is read from the ORIGINAL command line here, before
  ; any argument rebuilding below (the rebuilt form intentionally drops
  ; it). A marked invocation that is still unelevated must never request
  ; elevation again.
  StrCpy $CCSFlagReloaded "0"
  ClearErrors
  ${GetOptions} $CMDLINE "/CCSReloaded" $R0
  ${IfNot} ${Errors}
    StrCpy $CCSFlagReloaded "1"
  ${EndIf}
  ; Recognized flags from the original command line, kept across rebuilds.
  StrCpy $CCSFlagUpdate "0"
  ClearErrors
  ${GetOptions} $CMDLINE "/UPDATE" $R0
  ${IfNot} ${Errors}
    StrCpy $CCSFlagUpdate "1"
  ${EndIf}
  StrCpy $CCSFlagDeleteAppData "0"
  ClearErrors
  ${GetOptions} $CMDLINE "/DELETEAPPDATA" $R0
  ${IfNot} ${Errors}
    StrCpy $CCSFlagDeleteAppData "1"
  ${EndIf}
  ; Preset the template mode vars from the original command line now,
  ; before $CMDLINE is rebuilt below (and MULTIUSER_UNINIT may rewrite
  ; it again). The template GetOptions calls use scratch output vars so
  ; they cannot clear these presets when a flag is gone from $CMDLINE.
  ${If} $CCSFlagUpdate == "1"
    StrCpy $UpdateMode 1
  ${EndIf}
  ${If} $CCSFlagDeleteAppData == "1"
    StrCpy $DeleteAppDataCheckboxState 1
  ${EndIf}

  ; Scope determination by image binding first, directory equality
  ; second. Machine scope requires the running image to BE the
  ; registered machine install's uninstaller: the canonical final path
  ; of $EXEPATH (opened by handle, never string-compared forms) must
  ; equal the canonical final path of uninstall.exe in the registered
  ; machine directory (HKLM manufacturer/product default value, read
  ; in the 64-bit view). The one exception is an NSIS TEMP child: when
  ; NSIS copies the uninstaller to TEMP (started without _?=), the
  ; running image lives under the canonical TEMP directory and the
  ; original image at $INSTDIR\uninstall.exe is the installed one.
  ; Machine scope additionally requires the canonical original install
  ; directory to equal the canonical registered machine directory and
  ; the registered directory to be the Program Files product directory
  ; or nested in it. An unbound image pointed at the registered
  ; machine directory (for example a per-user uninstaller launched
  ; with _?= set to it, elevated or not) refuses and touches nothing.
  ReadRegStr $CCSMachineDir HKLM "${MANUPRODUCTKEY}" ""
  StrCpy $CCSIsMachineScope "0"
  StrCpy $CCSIsBoundMachine "0"
  ${If} $CCSMachineDir != ""
    StrCpy $CCSMachineDirLower $CCSMachineDir
    !insertmacro CCS_LOWER_INPLACE $CCSMachineDirLower
    !insertmacro CCS_TRY_FINAL_PATH "$CCSMachineDir\uninstall.exe" $CCSFinalInstalled
    !insertmacro CCS_TRY_FINAL_PATH "$EXEPATH" $CCSFinalRunning
    !insertmacro CCS_TRY_FINAL_PATH "$CCSOrigInstDir\uninstall.exe" $CCSFinalOrigImage
    !insertmacro CCS_TRY_FINAL_PATH "$CCSOrigInstDir" $CCSFinalOrigDir
    !insertmacro CCS_TRY_FINAL_PATH "$CCSMachineDir" $CCSFinalRegDir
    !insertmacro CCS_TRY_FINAL_PATH "$TEMP" $CCSFinalTempDir
    !insertmacro CCS_LOWER_INPLACE $CCSFinalInstalled
    !insertmacro CCS_LOWER_INPLACE $CCSFinalRunning
    !insertmacro CCS_LOWER_INPLACE $CCSFinalOrigImage
    !insertmacro CCS_LOWER_INPLACE $CCSFinalOrigDir
    !insertmacro CCS_LOWER_INPLACE $CCSFinalRegDir
    !insertmacro CCS_LOWER_INPLACE $CCSFinalTempDir
    ${If} $CCSFinalInstalled != ""
      ${If} $CCSFinalRunning == $CCSFinalInstalled
        StrCpy $CCSIsBoundMachine "1"
      ${ElseIf} $CCSFinalOrigImage == $CCSFinalInstalled
        ${If} $CCSFinalTempDir != ""
          StrLen $R0 $CCSFinalTempDir
          StrCpy $R1 ""
          StrCpy $R4 "0"
          StrCpy $R6 $CCSFinalRunning
          .CCSHandleTempPrefix:
            IntCmp $R4 $R0 .CCSHandleTempPrefixDone
            StrCpy $R5 $R6 1
            StrCmp $R5 "" .CCSHandleTempPrefixDone
            StrCpy $R1 "$R1$R5"
            StrCpy $R6 $R6 "" 1
            IntOp $R4 $R4 + 1
            Goto .CCSHandleTempPrefix
          .CCSHandleTempPrefixDone:
          ${If} $R1 == $CCSFinalTempDir
            StrCpy $R2 $R6 1
            ${If} $R2 == '\'
              StrCpy $CCSIsBoundMachine "1"
            ${EndIf}
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ${If} $CCSFinalOrigDir != ""
    ${AndIf} $CCSFinalOrigDir == $CCSFinalRegDir
    ${AndIf} $CCSIsBoundMachine == "0"
      !insertmacro CCS_LOG_STAGE "stage unoninit: running image is not the installed machine uninstaller, refusing"
      !insertmacro CCS_UNINSTALL_REFUSE "Run the uninstaller from Settings, Apps."
    ${EndIf}
    ${If} $CCSIsBoundMachine == "1"
    ${AndIf} $CCSFinalOrigDir == $CCSFinalRegDir
      StrCpy $CCSPfProduct "$PROGRAMFILES64\${PRODUCTNAME}"
      !insertmacro CCS_LOWER_INPLACE $CCSPfProduct
      StrLen $R0 $CCSPfProduct
      ; Prefix-compare the first $R0 chars (variable maxlen is not allowed):
      ; consume a scratch copy one literal-offset char at a time.
      StrCpy $R1 ""
      StrCpy $R4 "0"
      StrCpy $R6 $CCSMachineDirLower
      .CCSHandleMachinePrefix:
        IntCmp $R4 $R0 .CCSHandleMachinePrefixDone
        StrCpy $R5 $R6 1
        StrCmp $R5 "" .CCSHandleMachinePrefixDone
        StrCpy $R1 "$R1$R5"
        StrCpy $R6 $R6 "" 1
        IntOp $R4 $R4 + 1
        Goto .CCSHandleMachinePrefix
      .CCSHandleMachinePrefixDone:
      ${If} $R1 == $CCSPfProduct
        StrCpy $R2 $R6 1
        StrLen $R3 $CCSMachineDirLower
        ${If} $R3 == $R0
        ${OrIf} $R2 == '\'
          StrCpy $CCSIsMachineScope "1"
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ${If} $CCSIsMachineScope == "1"
    ; Machine scope: normalize the command line to the AllUsers form so
    ; MULTIUSER_UNINIT selects it regardless of the flags actually passed.
    StrCpy $R8 ""
    ${If} ${Silent}
      StrCpy $R8 "$R8 /S"
    ${EndIf}
    ${If} $PassiveMode = 1
      StrCpy $R8 "$R8 /P"
    ${EndIf}
    ${If} $CCSFlagUpdate == "1"
      StrCpy $R8 "$R8 /UPDATE"
    ${EndIf}
    ${If} $CCSFlagDeleteAppData == "1"
      StrCpy $R8 "$R8 /DELETEAPPDATA"
    ${EndIf}
    StrCpy $R8 "$R8 /AllUsers"
    StrCpy $CMDLINE '"$EXEPATH"$R8'

    ${If} $CCSInstallerElevated != "1"
      ; Silent machine uninstalls never relaunch: exit 740, no writes.
      ${If} ${Silent}
        !insertmacro WriteErrorToConsole "Silent all-users uninstalls need an elevated caller. Run the uninstaller from Settings, Apps.$\n"
        SetErrorLevel 740
        Quit
      ${EndIf}
      ${If} $CCSFlagReloaded == "1"
        !insertmacro CCS_LOG_STAGE "stage unoninit: relaunched uninstaller is still not elevated, refusing AllUsers uninstall"
        ${If} $PassiveMode = 1
          !insertmacro WriteErrorToConsole "Run the uninstaller from Settings, Apps.$\n"
        ${Else}
          MessageBox MB_ICONSTOP "Run the uninstaller from Settings, Apps."
        ${EndIf}
        Abort
      ${EndIf}
      ; Only the verified installed uninstaller under the registered
      ; machine directory may be relaunched elevated, never this
      ; executable by path. It must exist as a plain file, every ancestor
      ; from the drive root down must pass the admin-only trust check,
      ; and the tree must pass install-target validation.
      StrCpy $CCSMachineUninstallPath "$CCSMachineDir\uninstall.exe"
      !insertmacro CCS_GET_FILE_ATTRS "$CCSMachineUninstallPath"
      StrCpy $R8 "0"
      ${If} $0 <> -1
        IntOp $1 $0 & 0x0400
        IntOp $2 $0 & 0x0010
        ${If} $1 == 0
        ${AndIf} $2 == 0
          StrCpy $R8 "1"
        ${EndIf}
      ${EndIf}
      ${If} $R8 == "0"
        !insertmacro CCS_LOG_STAGE "stage unoninit: installed uninstaller missing or not a plain file, refusing elevation"
        ${If} $PassiveMode = 1
          !insertmacro WriteErrorToConsole "Run the uninstaller from Settings, Apps.$\n"
        ${Else}
          MessageBox MB_ICONSTOP "Run the uninstaller from Settings, Apps."
        ${EndIf}
        Abort
      ${EndIf}
      StrCpy $INSTDIR $CCSMachineDir
      ; No window exists yet, so a refusal needs the message box of "page".
      !insertmacro CCS_VALIDATE_ANCESTOR_CHAIN "$CCSMachineDir" "page"
      !insertmacro CCS_OPEN_HANDLE_AT "$CCSMachineUninstallPath" 0x00020080 0 "page"
      !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 1 "page" Ace10)
      !insertmacro CCS_CLOSE_HANDLE $R1
      !insertmacro CCS_VALIDATE_EXISTING_TREE "page"
      ; Rebuild parameters: _?= stays last and points at the machine dir.
      StrCpy $R8 "/AllUsers"
      ${If} $PassiveMode = 1
        StrCpy $R8 "$R8 /P"
      ${EndIf}
      ${If} $CCSFlagUpdate == "1"
        StrCpy $R8 "$R8 /UPDATE"
      ${EndIf}
      ${If} $CCSFlagDeleteAppData == "1"
        StrCpy $R8 "$R8 /DELETEAPPDATA"
      ${EndIf}
      StrCpy $R8 "$R8 /CCSReloaded _?=$CCSMachineDir"
      !insertmacro CCS_LOG_STAGE "stage unoninit: restarting installed uninstaller with administrator rights for AllUsers uninstall"
      HideWindow
      ClearErrors
      ExecShell "runas" "$CCSMachineUninstallPath" "$R8" SW_SHOW
      ${If} ${Errors}
        BringToFront
      ${Else}
        Quit
      ${EndIf}
      ${If} $PassiveMode = 1
        !insertmacro WriteErrorToConsole "Administrator approval was declined or could not be started, so the all-users uninstall cannot continue.$\n"
      ${Else}
        MessageBox MB_ICONSTOP "Administrator approval was declined or could not be started, so the all-users uninstall cannot continue."
      ${EndIf}
      Abort
    ${EndIf}
  ${Else}
    ; An elevated run never acts on a per-user install, as in the installer:
    ; its folder and registry values belong to an unelevated account.
    ${If} $CCSInstallerElevated == "1"
      !insertmacro CCS_LOG_STAGE "stage unoninit: refusing elevated per-user uninstall"
      !insertmacro CCS_UNINSTALL_REFUSE "Run this uninstaller without administrator rights. To remove the app for all users, use Settings, Apps."
    ${EndIf}
    ; Per-user scope: this executable is not the registered machine
    ; uninstaller, so it can never touch the machine copy or its
    ; registration. Force the CurrentUser form for MULTIUSER_UNINIT
    ; whatever flags were passed.
    StrCpy $R8 ""
    ${If} ${Silent}
      StrCpy $R8 "$R8 /S"
    ${EndIf}
    ${If} $PassiveMode = 1
      StrCpy $R8 "$R8 /P"
    ${EndIf}
    ${If} $CCSFlagUpdate == "1"
      StrCpy $R8 "$R8 /UPDATE"
    ${EndIf}
    ${If} $CCSFlagDeleteAppData == "1"
      StrCpy $R8 "$R8 /DELETEAPPDATA"
    ${EndIf}
    StrCpy $R8 "$R8 /CurrentUser"
    StrCpy $CMDLINE '"$EXEPATH"$R8'
    StrCpy $MultiUser.InstallMode "CurrentUser"
  ${EndIf}
!macroend

; Validates every ancestor of TARGETPATH from the drive root down: each
; prefix is opened by handle (no reparse points, exact final path) and must
; have a trusted owner with no non-admin writable ACE. The drive root uses
; the root-append allowance; deeper ancestors use the strict write mask.
!macro CCS_VALIDATE_ANCESTOR_CHAIN TARGETPATH FAIL_MODE
  StrCpy $CCSChainPath "${TARGETPATH}"
  ; Drive root prefix ("C:\\" from the first three characters).
  StrCpy $CCSChainPrefix $CCSChainPath 3
  !insertmacro CCS_OPEN_HANDLE_AT "$CCSChainPrefix" 0x00020080 1 "${FAIL_MODE}"
  !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 1 0 "${FAIL_MODE}" Ace11)
  !insertmacro CCS_CLOSE_HANDLE $R1
  ; Remainder after the drive prefix, walked one component at a time.
  ; Drop the first three chars with literal-offset copies (a negative
  ; maxlen truncates from the end in NSIS, so it cannot drop from the
  ; front), then consume the remainder from the front the same way.
  ; Each completed component prefix is validated before its trailing
  ; separator is appended, because the exact final-path check rejects
  ; a trailing separator on non-root paths.
  StrCpy $CCSChainRest $CCSChainPath
  StrCpy $R1 $CCSChainRest "" 1
  StrCpy $R1 $R1 "" 1
  StrCpy $R1 $R1 "" 1
  StrCpy $CCSChainRest $R1
  .CCSChainLoop:
    StrCmp $CCSChainRest "" .CCSChainFinished
  .CCSChainFind:
    StrCpy $CCSChainChar $CCSChainRest 1
    StrCmp $CCSChainChar "" .CCSChainLast
    StrCmp $CCSChainChar '\' .CCSChainFound
    StrCpy $CCSChainPrefix "$CCSChainPrefix$CCSChainChar"
    StrCpy $R1 $CCSChainRest "" 1
    StrCpy $CCSChainRest $R1
    Goto .CCSChainFind
  .CCSChainFound:
    !insertmacro CCS_OPEN_HANDLE_AT "$CCSChainPrefix" 0x00020080 1 "${FAIL_MODE}"
    !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 0 "${FAIL_MODE}" Ace12)
    !insertmacro CCS_CLOSE_HANDLE $R1
    StrCpy $CCSChainPrefix "$CCSChainPrefix$CCSChainChar"
    StrCpy $R1 $CCSChainRest "" 1
    StrCpy $CCSChainRest $R1
    Goto .CCSChainLoop
  .CCSChainLast:
    StrCpy $CCSChainPrefix "$CCSChainPrefix$CCSChainRest"
    StrCpy $CCSChainRest ""
    !insertmacro CCS_OPEN_HANDLE_AT "$CCSChainPrefix" 0x00020080 1 "${FAIL_MODE}"
    !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 0 "${FAIL_MODE}" Ace12)
    !insertmacro CCS_CLOSE_HANDLE $R1
    Goto .CCSChainLoop
  .CCSChainFinished:
!macroend

; Validates a preexisting AllUsers install before anything may touch the
; install directory or run a previous uninstaller. Called from
; `NSIS_HOOK_PREMAINTENANCE` (before stock `PageReinstall` can display or run
; `ExecWait '$UninstallCommand'` / `Delete` / `RMDir`) and from
; `NSIS_HOOK_ONINIT` for automated silent/passive/update runs, where page
; functions must not be the only line of defense. A preexisting tree that is
; not already fully trusted (protected DACL, trusted owner, no non-admin
; writable ACEs, no reparse points) is refused deterministically; ACLs are
; never reset or repaired in place during an upgrade.
!macro CCS_VALIDATE_EXISTING_INSTALL FAIL_MODE
  ${If} $MultiUser.InstallMode == "AllUsers"
    !insertmacro CCS_LOG_STAGE "stage validate-existing: start"
    !insertmacro CCS_REFUSE_PENDING_RESTART "${FAIL_MODE}"
    ; FindWixInstall must run first: the stock reinstall page only calls it
    ; inside PageReinstall, after this hook on first entry, so checking
    ; $WixSearchResult without searching would never see a WiX install.
    Call FindWixInstall
    ${If} $WixSearchResult != ""
      !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing unverified prior WiX uninstaller execution in AllUsers mode."
    ${EndIf}

    ReadRegStr $ExistingUninstallKeyValue SHCTX "${UNINSTKEY}" ""
    ReadRegStr $ExistingUninstallString SHCTX "${UNINSTKEY}" "UninstallString"
    ReadRegStr $PreviousInstallDir SHCTX "${MANUPRODUCTKEY}" ""

    !insertmacro CCS_GET_FILE_ATTRS "$PROGRAMFILES64\${PRODUCTNAME}"
    StrCpy $R9 $0

    ${If} "$ExistingUninstallKeyValue$ExistingUninstallString$PreviousInstallDir" != ""
    ${OrIf} $R9 <> -1
      ${If} $INSTDIR != "$PROGRAMFILES64\${PRODUCTNAME}"
        !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing AllUsers maintenance outside Program Files."
      ${EndIf}
      ${If} $PreviousInstallDir != ""
      ${AndIf} $PreviousInstallDir != "$PROGRAMFILES64\${PRODUCTNAME}"
        !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing tampered prior AllUsers install location."
      ${EndIf}
      ; Only the explicitly quoted installed path is trusted. An unquoted
      ; legacy UninstallString is refused here instead of being passed
      ; through to stock maintenance for ExecWait.
      ${If} $ExistingUninstallString != ""
      ${AndIf} $ExistingUninstallString != "$\"$PROGRAMFILES64\${PRODUCTNAME}\uninstall.exe$\""
        !insertmacro CCS_FAIL "${FAIL_MODE}" "Refusing untrusted prior AllUsers uninstaller command."
      ${EndIf}

      !insertmacro CCS_VALIDATE_ROOT_AND_ANCESTORS "${FAIL_MODE}"
      !insertmacro CCS_LOG_STAGE "stage validate-existing: ancestors validated"
      ${If} $ExistingUninstallString != ""
        ; A present uninstaller must pass handle verification before stock
        ; maintenance may execute it. An absent one cannot run at all, so a
        ; leftover uninstall registration with no install directory falls
        ; through to the reinstall path instead of blocking recovery.
        !insertmacro CCS_GET_FILE_ATTRS "$PROGRAMFILES64\${PRODUCTNAME}\uninstall.exe"
        ${If} $0 <> -1
          !insertmacro CCS_OPEN_HANDLE_AT "$PROGRAMFILES64\${PRODUCTNAME}\uninstall.exe" 0x00020080 0 "${FAIL_MODE}"
          !insertmacro CCS_ASSERT_HANDLE_SECURITY 1 0 0 1 "${FAIL_MODE}" Ace14)
          !insertmacro CCS_CLOSE_HANDLE $R1
        ${ElseIf} $1 <> 2
        ${AndIf} $1 <> 3
          !insertmacro CCS_FAIL "${FAIL_MODE}" "Inaccessible registered uninstaller during maintenance validation."
        ${Else}
          !insertmacro CCS_LOG_STAGE "stage validate-existing: registered uninstaller absent, nothing to execute"
        ${EndIf}
      ${EndIf}
      !insertmacro CCS_GET_FILE_ATTRS "$INSTDIR"
      ${If} $0 <> -1
        !insertmacro CCS_VALIDATE_EXISTING_TREE "${FAIL_MODE}"
      ${ElseIf} $1 <> 2
      ${AndIf} $1 <> 3
        !insertmacro CCS_FAIL "${FAIL_MODE}" "Inaccessible AllUsers install directory during maintenance validation."
      ${EndIf}
      !insertmacro CCS_LOG_STAGE "stage validate-existing: existing tree validated"
    ${EndIf}
    !insertmacro CCS_LOG_STAGE "stage validate-existing: done"
  ${EndIf}
!macroend

; Runs inside `Page custom CCS_PageReinstall CCS_PageLeaveReinstall` BEFORE stock
; maintenance can display or run `ExecWait '$UninstallCommand'` / `Delete` / `RMDir`.
!macro NSIS_HOOK_PREMAINTENANCE
  !insertmacro CCS_VALIDATE_EXISTING_INSTALL "page"
!macroend

; Runs in `.onInit` after MULTIUSER_INIT. Refuses a CurrentUser install mode
; reached by default (rather than by explicit flag, already refused in
; NSIS_HOOK_ONINIT_EARLY) when this process token is elevated, before any
; page, maintenance or extraction. Automated silent, passive and update
; runs also validate any existing AllUsers install here, before any page,
; section or previous-uninstaller execution can touch the install directory.
!macro NSIS_HOOK_ONINIT
  ; Stock MultiUser hides the install-mode page from standard tokens (its
  ; page pre-function aborts unless Privileges is Admin/Power), so a
  ; standard user could never choose All users and reach the relaunch.
  ; For interactive runs only, present the page with All users preselected:
  ; spoofing Privileges here (after MULTIUSER_INIT already ran) only affects
  ; the page pre-function check and the InstallMode.AllUsers function guard,
  ; both of which must pass for the choice to take effect. CCS_ModePageLeave
  ; then relaunches elevated when All users is confirmed; the token itself
  ; is never elevated by this.
  ${If} $CCSInstallerElevated != "1"
  ${AndIf} $MultiUser.Privileges != "Admin"
  ${AndIf} $MultiUser.Privileges != "Power"
    ${If} ${Silent}
    ${Else}
      ${If} $PassiveMode <> 1
      ${AndIf} $UpdateMode <> 1
        StrCpy $MultiUser.Privileges "Admin"
        StrCpy $MultiUser.InstallMode "AllUsers"
        !insertmacro CCS_LOG_STAGE "stage oninit: showing install-mode page to a standard token with All users preselected"
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ${If} $MultiUser.InstallMode == "CurrentUser"
  ${AndIf} $CCSInstallerElevated == "1"
    !insertmacro CCS_LOG_STAGE "stage oninit: refusing elevated CurrentUser install"
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
      !insertmacro WriteErrorToConsole "Refusing a per-user install from an elevated installer. Run the installer without administrator rights to install for the current user, or add /AllUsers to install for all users.$\n"
    ${Else}
      MessageBox MB_ICONSTOP "Refusing a per-user install from an elevated installer.$\r$\nRun the installer without administrator rights to install for the current user, or add /AllUsers to install for all users."
    ${EndIf}
    Abort
  ${EndIf}
  ${If} $MultiUser.InstallMode == "AllUsers"
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
    ${OrIf} $UpdateMode = 1
      !insertmacro CCS_VALIDATE_EXISTING_INSTALL "page"
    ${EndIf}
  ${EndIf}
!macroend

; Runs BEFORE `SetOutPath $INSTDIR`, `File`, and `WriteUninstaller` via custom
; `windows/installer.nsi`. Validates destination and trusted ancestors, creates
; absent `$INSTDIR` atomically with final protected security descriptor, or fails
; closed on any untrusted preexisting directory/file without ACL resets.
!macro NSIS_HOOK_PREINSTALL
  ${If} $MultiUser.InstallMode == "CurrentUser"
  ${AndIf} $CCSInstallerElevated == "1"
    !insertmacro CCS_LOG_STAGE "stage preinstall: refusing elevated CurrentUser install"
    Abort "Refusing a per-user install from an elevated installer. Run the installer without administrator rights to install for the current user, or choose All users."
  ${EndIf}
  ${If} $MultiUser.InstallMode == "AllUsers"
    !insertmacro CCS_LOG_STAGE "stage preinstall: start"
    !insertmacro CCS_REFUSE_PENDING_RESTART "section"
    ${If} $INSTDIR == "$PROGRAMFILES64\${PRODUCTNAME}"
      ReadRegStr $R0 SHCTX "${UNINSTKEY}" "MainBinaryName"
      ${If} $R0 != ""
      ${AndIf} $R0 != "${MAINBINARYNAME}.exe"
        !insertmacro CCS_LOG_STAGE "stage preinstall: unexpected prior MainBinaryName in AllUsers registry"
        Abort "Refusing unexpected prior MainBinaryName in AllUsers registry."
      ${EndIf}
      !insertmacro CCS_LOG_STAGE "stage preinstall: registry checked, validating drive root and Program Files"
      !insertmacro CCS_VALIDATE_ROOT_AND_ANCESTORS "section"
      !insertmacro CCS_LOG_STAGE "stage preinstall: ancestors validated"

      !insertmacro CCS_GET_FILE_ATTRS "$INSTDIR"
      ${If} $0 = -1
        ${If} $1 <> 2
        ${AndIf} $1 <> 3
          !insertmacro CCS_LOG_STAGE "stage preinstall: install target inaccessible, Win32 error $1"
          Abort "Refusing inaccessible AllUsers install target."
        ${EndIf}
        !insertmacro CCS_LOG_STAGE "stage preinstall: install target absent (Win32 error $1), creating protected directory"
        !insertmacro CCS_CREATE_PROTECTED_DIR "$INSTDIR"
        !insertmacro CCS_LOG_STAGE "stage preinstall: protected install directory created"
      ${Else}
        !insertmacro CCS_LOG_STAGE "stage preinstall: existing install tree present, validating before writes"
        !insertmacro CCS_VALIDATE_EXISTING_TREE "section"
        !insertmacro CCS_LOG_STAGE "stage preinstall: existing install tree validated"
      ${EndIf}

      !insertmacro CCS_LOG_STAGE "stage preinstall: validated trusted AllUsers destination $INSTDIR before writes"
    ${Else}
      !insertmacro CCS_LOG_STAGE "stage preinstall: install directory is not the Program Files target"
      Abort "Refusing AllUsers install outside $PROGRAMFILES64\${PRODUCTNAME}."
    ${EndIf}
  ${EndIf}
!macroend

; Runs after files are written inside protected `$INSTDIR`. Applies final owner
; (`S-1-5-32-544`) and protected DACL atomically via handle `SetSecurityInfo`
; after verifying handle integrity and executes `--check-admin-retry`.
!macro NSIS_HOOK_POSTINSTALL
  ${If} $MultiUser.InstallMode == "AllUsers"
    !insertmacro CCS_LOG_STAGE "stage postinstall: start"
    ${If} $INSTDIR == "$PROGRAMFILES64\${PRODUCTNAME}"
      ReadRegStr $R0 SHCTX "${UNINSTKEY}" "MainBinaryName"
      ${If} $R0 != ""
      ${AndIf} $R0 != "${MAINBINARYNAME}.exe"
        !insertmacro CCS_LOG_STAGE "stage postinstall: unexpected prior MainBinaryName in AllUsers registry"
        Abort "Refusing unexpected prior MainBinaryName in AllUsers registry."
      ${EndIf}
      !insertmacro CCS_VALIDATE_ROOT_AND_ANCESTORS "section"
      !insertmacro CCS_LOG_STAGE "stage postinstall: ancestors validated, hardening install directory"
      !insertmacro CCS_HARDEN_VERIFIED_HANDLE "$INSTDIR" 1
      !insertmacro CCS_LOG_STAGE "stage postinstall: install directory hardened, hardening ccs-elevate.exe"
      !insertmacro CCS_HARDEN_VERIFIED_HANDLE "$INSTDIR\ccs-elevate.exe" 0
      !insertmacro CCS_LOG_STAGE "stage postinstall: ccs-elevate.exe hardened, hardening cleancodeshit-desktop.exe"
      !insertmacro CCS_HARDEN_VERIFIED_HANDLE "$INSTDIR\cleancodeshit-desktop.exe" 0
      !insertmacro CCS_LOG_STAGE "stage postinstall: cleancodeshit-desktop.exe hardened, hardening uninstall.exe"
      !insertmacro CCS_HARDEN_VERIFIED_HANDLE "$INSTDIR\uninstall.exe" 0
      !insertmacro CCS_LOG_STAGE "stage postinstall: uninstall.exe hardened"

      !insertmacro CCS_GET_FILE_ATTRS "$INSTDIR\licenses"
      ${If} $0 <> -1
        !insertmacro CCS_LOG_STAGE "stage postinstall: hardening licenses directory and files"
        !insertmacro CCS_ENSURE_AND_HARDEN_DIR "$INSTDIR\licenses"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\cleancodeshit.txt"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\archivo-black.txt"
        !insertmacro CCS_HARDEN_IF_PRESENT "$INSTDIR\licenses\ibm-plex-mono.txt"
        !insertmacro CCS_LOG_STAGE "stage postinstall: licenses hardened"
      ${ElseIf} $1 <> 2
      ${AndIf} $1 <> 3
        !insertmacro CCS_LOG_STAGE "stage postinstall: licenses directory inaccessible, Win32 error $1"
        Abort "Refusing inaccessible AllUsers licenses directory."
      ${EndIf}

      !insertmacro CCS_LOG_STAGE "stage postinstall: running --check-admin-retry"
      nsExec::ExecToStack '"$INSTDIR\cleancodeshit-desktop.exe" --check-admin-retry'
      Pop $0
      Pop $1
      !insertmacro CCS_LOG_STAGE "stage postinstall: --check-admin-retry exit $0 output $1"
      ${If} $0 != "0"
        !insertmacro CCS_LOG_STAGE "stage postinstall: runtime helper trust verification failed"
        Abort "Installed AllUsers binaries failed runtime helper trust verification."
      ${EndIf}
      !insertmacro CCS_LOG_STAGE "stage postinstall: verified handle-hardened AllUsers install and helper trust in $INSTDIR"
    ${Else}
      !insertmacro CCS_LOG_STAGE "stage postinstall: install directory is not the Program Files target"
      Abort "Refusing AllUsers hardening outside $PROGRAMFILES64\${PRODUCTNAME}."
    ${EndIf}
  ${EndIf}
!macroend

; Runs in `Section Uninstall`. The template used here has no block that deletes
; app data; zeroing `$DeleteAppDataCheckboxState` keeps the stock one off as well,
; so `RmDir /r` never runs
; on either LocalAppData or Roaming AppData.
!macro NSIS_HOOK_PREUNINSTALL
  !if "${BUNDLEID}" != "${CCS_DATA_DIR}"
    !error "installerHooks expects ${CCS_DATA_DIR} but the bundle identifier is ${BUNDLEID}"
  !endif
  ${If} $DeleteAppDataCheckboxState = 1
  ${OrIf} $CCSFlagDeleteAppData == "1"
    StrCpy $CCSDeleteRegistryRequested 1
  ${Else}
    StrCpy $CCSDeleteRegistryRequested 0
  ${EndIf}
  StrCpy $DeleteAppDataCheckboxState 0
!macroend

; Runs at the end of `Section Uninstall`. When not updating, honors an explicit
; request for installer registry cleanup while preserving all user data and cache.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $CCSFlagUpdate == "0"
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
