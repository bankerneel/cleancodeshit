// Checks for the fail-closed Windows uninstall behavior in src-tauri/windows/.
//
//   node verify-uninstall-cleanup.mjs static
//       Reads the config, hook source, and language file only. Runs anywhere.
//   node verify-uninstall-cleanup.mjs fixture <installer.exe>
//       Installs and uninstalls the built installer on a GitHub-hosted, disposable Windows
//       runner. It refuses to run anywhere else.
//
// In fail-closed mode, Tauri's bundled RmDir /r delete-app-data block and /DELETEAPPDATA
// directory deletes are disabled, the checkbox text accurately describes registry-only
// cleanup, and %LOCALAPPDATA%\app.cleancodeshit.desktop, %APPDATA%\app.cleancodeshit.desktop,
// sibling folders, and junctions/symlinks are preserved across all uninstall modes and /UPDATE.
import { spawnSync } from "node:child_process";
import {
  chmodSync, copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, rmdirSync, symlinkSync, unlinkSync, writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const tauriDir = join(root, "apps/desktop/src-tauri");
const conf = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8"));
const OWNED = "app.cleancodeshit.desktop";
const REG_KEY = "HKCU\\Software\\cleancodeshit\\Clean Code Shit";
const HKLM_REG_KEY = "HKLM\\Software\\cleancodeshit\\Clean Code Shit";

const REQUIRED_LANG_STRINGS = [
  "addOrReinstall",
  "alreadyInstalled",
  "alreadyInstalledLong",
  "appRunning",
  "noPermissionToCloseApp",
  "appRunningOkKill",
  "chooseMaintenanceOption",
  "chooseHowToInstall",
  "createDesktop",
  "dontUninstall",
  "dontUninstallDowngrade",
  "failedToKillApp",
  "installingWebview2",
  "newerVersionInstalled",
  "older",
  "olderOrUnknownVersionInstalled",
  "silentDowngrades",
  "unableToUninstall",
  "uninstallApp",
  "uninstallBeforeInstalling",
  "unknown",
  "webview2AbortError",
  "webview2DownloadError",
  "webview2DownloadSuccess",
  "webview2Downloading",
  "webview2InstallError",
  "webview2InstallSuccess",
  "deleteAppData",
];

function need(condition, message) {
  if (!condition) throw new Error(message);
}

function verifyStatic() {
  need(conf.identifier === OWNED, `Bundle identifier is ${conf.identifier}, expected ${OWNED}`);
  const nsis = conf.bundle?.windows?.nsis;
  need(nsis, "bundle.windows.nsis is missing");
  need(nsis.installMode === "both", "NSIS install mode is not both");
  need(nsis.installerHooks === "./windows/hooks.nsh", "bundle.windows.nsis.installerHooks is not ./windows/hooks.nsh");
  need(
    Array.isArray(nsis.languages) && nsis.languages.length === 1 && nsis.languages[0] === "English",
    "bundle.windows.nsis.languages must be [\"English\"]",
  );
  need(
    nsis.customLanguageFiles?.English === "./windows/english.nsh",
    "bundle.windows.nsis.customLanguageFiles.English is not ./windows/english.nsh",
  );
  need(nsis.template === "./windows/installer.nsi", "bundle.windows.nsis.template must be ./windows/installer.nsi");
  need(
    conf.bundle?.windows?.webviewInstallMode?.type === "skip",
    "bundle.windows.webviewInstallMode must be skip so no bootstrapper is downloaded or run",
  );

  const hooksPath = join(tauriDir, "windows/hooks.nsh");
  need(existsSync(hooksPath), "windows/hooks.nsh is missing");
  const hooksSource = readFileSync(hooksPath, "utf8");
  need(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(hooksSource), "hooks.nsh must be plain ASCII");
  const code = hooksSource
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith(";"))
    .join("\n");

  // Separate the postinstall hardening section from the uninstall/common code so
  // uninstall hooks retain strict zero-process / zero-INSTDIR guarantees while
  // per-machine postinstall hardening is audited under its own strict contract.
  const preIdx = code.indexOf("!macro NSIS_HOOK_PREUNINSTALL");
  need(preIdx >= 0, "hooks.nsh lacks NSIS_HOOK_PREUNINSTALL");
  const uninstallAndHeader = code.slice(0, code.indexOf("!define CCS_DIR_SDDL")) + code.slice(preIdx);
  for (const [pattern, why] of [
    [/\bRMDir\b/i, "RMDir"],
    [/(^|\s)Delete\s/i, "Delete (file delete)"],
    [/\bSetFileAttributes/i, "SetFileAttributes"],
    [/\bRemoveDirectory/i, "RemoveDirectory"],
    [/\bDeleteFile/i, "DeleteFile"],
    [/\bnsExec\b|\bExec(Wait|Shell|ShellWait|Cmd)?\b/i, "process execution"],
    [/\bcmd(\.exe)?\b|powershell|\brd\s|\brmdir\b|\bdel\s/i, "shell commands"],
    [/\$APPDATA\b|\$LOCALAPPDATA\b|\$PROFILE\b|\$DOCUMENTS\b|\$DESKTOP\b|\$TEMP\b/i, "a user folder variable"],
    [/\$INSTDIR\b/i, "INSTDIR"],
  ]) need(!pattern.test(uninstallAndHeader), `hooks.nsh uninstall/common code uses ${why}`);

  const at = (text, from = 0) => {
    const index = code.indexOf(text, from);
    need(index >= 0, `hooks.nsh lacks: ${text}`);
    return index;
  };
  need(code.includes(`!define CCS_DATA_DIR "${OWNED}"`), "CCS_DATA_DIR is not the bundle identifier");

  const templatePath = join(tauriDir, "windows/installer.nsi");
  need(existsSync(templatePath), "windows/installer.nsi template is missing");
  const templateSource = readFileSync(templatePath, "utf8");
  need(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(templateSource), "installer.nsi must be plain ASCII");
  const templateCode = templateSource
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith(";"))
    .join("\n");
  need(templateCode.includes('!include "{{installer_hooks}}"'), "installer.nsi must include installer_hooks");
  const pageCustomIdx = templateCode.indexOf("Page custom CCS_PageReinstall CCS_PageLeaveReinstall");
  need(pageCustomIdx >= 0, "installer.nsi must guard maintenance page with CCS_PageReinstall");
  need(
    templateCode.includes("!insertmacro NSIS_HOOK_PREMAINTENANCE"),
    "installer.nsi must invoke NSIS_HOOK_PREMAINTENANCE before PageReinstall and PageLeaveReinstall",
  );
  need(
    /Function GetPreviousInstallLocation\s+ReadRegStr \$PreviousInstallDir SHCTX "\$\{MANUPRODUCTKEY\}" ""\s+FunctionEnd/.test(templateCode),
    "installer.nsi must define GetPreviousInstallLocation for Tauri's reinstall page, reading the location that maintenance validates",
  );
  const preInstallMacroCallIdx = templateCode.indexOf("!insertmacro NSIS_HOOK_PREINSTALL");
  const setOutPathIdx = templateCode.indexOf("SetOutPath $INSTDIR");
  need(
    preInstallMacroCallIdx >= 0 && setOutPathIdx > preInstallMacroCallIdx,
    "installer.nsi must run NSIS_HOOK_PREINSTALL before SetOutPath $INSTDIR",
  );
  need(templateCode.includes("!insertmacro NSIS_HOOK_POSTINSTALL"), "installer.nsi must invoke NSIS_HOOK_POSTINSTALL");
  const preUninstIdx = templateCode.indexOf("!insertmacro NSIS_HOOK_PREUNINSTALL");
  const firstUninstDeleteIdx = templateCode.indexOf('Delete "$INSTDIR\\${MAINBINARYNAME}.exe"');
  need(
    preUninstIdx >= 0 && firstUninstDeleteIdx > preUninstIdx,
    "installer.nsi must invoke NSIS_HOOK_PREUNINSTALL before Section Uninstall deletes files",
  );
  need(
    templateCode.includes("!insertmacro NSIS_HOOK_POSTUNINSTALL"),
    "installer.nsi must invoke NSIS_HOOK_POSTUNINSTALL",
  );

  const installStart = at("!define CCS_DIR_SDDL");
  const preMaintIdx = at("!macro NSIS_HOOK_PREMAINTENANCE", installStart);
  const preInstallIdx = at("!macro NSIS_HOOK_PREINSTALL", preMaintIdx);
  const postInstallMacroIdx = at("!macro NSIS_HOOK_POSTINSTALL", preInstallIdx);
  need(preInstallIdx < postInstallMacroIdx, "hooks.nsh must define NSIS_HOOK_PREINSTALL before NSIS_HOOK_POSTINSTALL");
  const installBody = code.slice(installStart, preIdx);
  const preMaintBody = code.slice(preMaintIdx, preInstallIdx);
  const validateExistingIdx0 = code.indexOf("!macro CCS_VALIDATE_EXISTING_INSTALL", installStart);
  const validateExistingBody = code.slice(validateExistingIdx0, preMaintIdx);
  const preInstallBody = code.slice(preInstallIdx, postInstallMacroIdx);
  const postInstallBody = code.slice(postInstallMacroIdx, preIdx);
  for (const [pattern, why] of [
    [/\bRMDir\b/i, "RMDir"],
    [/(^|\s)Delete\s/i, "Delete (file delete)"],
    [/\bSetFileAttributes/i, "SetFileAttributes"],
    [/\bRemoveDirectory/i, "RemoveDirectory"],
    [/\bDeleteFile/i, "DeleteFile"],
    [/\bicacls\b/i, "icacls pathname hardening"],
    [/\/reset\b/i, "ACL /reset"],
    [/\bcmd(\.exe)?\b|powershell|pwsh|\brd\s|\brmdir\b|\bdel\s/i, "shell commands"],
    [/\$APPDATA\b|\$LOCALAPPDATA\b|\$PROFILE\b|\$DOCUMENTS\b|\$DESKTOP\b/i, "a user folder variable"],
    [/\/T\b/i, "recursive /T"],
  ]) need(!pattern.test(installBody), `hooks.nsh install hooks use ${why}`);
  // No $TEMP writes: the elevated installer must not write log files. The
  // single read-only use is the canonical TEMP probe for uninstaller
  // scope binding (CCS_TRY_FINAL_PATH), which only opens the directory.
  const tempUses = code.split("\n").filter((line) => line.includes("$TEMP"));
  need(
    tempUses.length === 1 && tempUses[0].includes('CCS_TRY_FINAL_PATH "$TEMP"'),
    "hooks must not use $TEMP except the read-only canonical temp probe",
  );
  need(
    installBody.includes("CreateFileW")
      && installBody.includes("GetFileInformationByHandle")
      && installBody.includes("GetFinalPathNameByHandleW")
      && installBody.includes("SetSecurityInfo")
      && installBody.includes("GetSecurityInfo"),
    "install hardening must verify handles and apply SetSecurityInfo atomically",
  );
  need(
    installBody.includes("CreateDirectoryW")
      && installBody.includes("ConvertStringSecurityDescriptorToSecurityDescriptorW"),
    "install hardening must create absent target directories atomically with SDDL security attributes",
  );
  need(preMaintBody.includes("CCS_VALIDATE_EXISTING_INSTALL"), "PREMAINTENANCE must delegate to the shared existing-install validation");
  need(validateExistingBody.includes('${If} $MultiUser.InstallMode == "AllUsers"'), "existing-install validation must require AllUsers mode");
  need(
    validateExistingBody.includes("UninstallString") && validateExistingBody.includes("CCS_VALIDATE_EXISTING_TREE"),
    "existing-install validation must verify registered uninstall command and prior tree before execution",
  );
  need(
    validateExistingBody.includes("registered uninstaller absent"),
    "existing-install validation must tolerate a leftover registration whose uninstaller file is absent",
  );
  need(preInstallBody.includes('${If} $MultiUser.InstallMode == "AllUsers"'), "PREINSTALL must require AllUsers mode");
  need(preInstallBody.includes('${If} $INSTDIR == "$PROGRAMFILES64\\${PRODUCTNAME}"'), "PREINSTALL must validate exact Program Files root");
  need(
    installBody.includes("FindFirst") && preInstallBody.includes("CCS_VALIDATE_EXISTING_TREE"),
    "PREINSTALL must validate ancestors and preexisting entries without migrating untrusted trees",
  );
  need(postInstallBody.includes('${If} $MultiUser.InstallMode == "AllUsers"'), "POSTINSTALL must require AllUsers mode");
  need(postInstallBody.includes('${If} $INSTDIR == "$PROGRAMFILES64\\${PRODUCTNAME}"'), "POSTINSTALL must validate exact Program Files root");
  need(
    postInstallBody.includes('"$INSTDIR\\ccs-elevate.exe"') && postInstallBody.includes('"$INSTDIR\\uninstall.exe"'),
    "POSTINSTALL must verify and lock ccs-elevate.exe and uninstall.exe handles",
  );
  need(postInstallBody.includes('"$INSTDIR\\cleancodeshit-desktop.exe" --check-admin-retry'), "POSTINSTALL must verify helper trust after writes");

  // Stage diagnostics: every failure path must name its stage in the log file
  // the fixture reads, and missing-target checks must capture the Win32 error
  // in the same System call that read the attributes.
  need(installBody.includes("CCS_LOG_STAGE"), "install hooks must emit stage log lines");
  need(!code.includes("cleancodeshit-installer-stages.log"), "hooks must not write a stage log file");
  need(!installBody.includes("FileOpen"), "install hooks must not open log files");
  need(installBody.includes('!insertmacro CCS_LOG_STAGE "stage failed:'), "CCS_FAIL must log the failing assertion");
  need(preInstallBody.includes("stage preinstall:"), "PREINSTALL must log its stages");
  need(postInstallBody.includes("stage postinstall:"), "POSTINSTALL must log its stages");
  need(postInstallBody.includes("--check-admin-retry exit"), "POSTINSTALL must log the runtime trust exit code");
  need(
    installBody.includes("CCS_GET_FILE_ATTRS") && installBody.includes("?e") && installBody.includes("Pop $1"),
    "missing-target checks must capture GetLastError in the same System call (?e)",
  );
  need(!code.includes("kernel32::GetLastError()"), "hooks must not read GetLastError in a separate System call");
  need(
    installBody.includes("*$R5(i .r1, i, i, i, i, i, i, i, i, i, i .r2)"),
    "handle metadata must read nNumberOfLinks at BY_HANDLE_FILE_INFORMATION offset 40",
  );
  need(
    !code.includes("&w128") && code.includes("lstrcpynW"),
    "SID strings must be copied with bounded exact-length reads, not fixed 256-byte reads",
  );
  const validateExistingIdx = code.indexOf("!macro CCS_VALIDATE_EXISTING_INSTALL");
  need(validateExistingIdx >= 0, "hooks.nsh lacks CCS_VALIDATE_EXISTING_INSTALL");
  const findWixIdx = code.indexOf("Call FindWixInstall", validateExistingIdx);
  const wixCheckIdx = code.indexOf('$WixSearchResult != ""', validateExistingIdx);
  need(
    findWixIdx >= 0 && wixCheckIdx > findWixIdx,
    "existing-install validation must run FindWixInstall before checking $WixSearchResult",
  );
  need(
    code.includes('ExistingUninstallString != "$\\"'),
    "maintenance validation must accept only the explicitly quoted installed uninstaller path",
  );
  need(
    !code.includes('ExistingUninstallString != "$PROGRAMFILES64'),
    "an unquoted legacy UninstallString must be refused, never passed to maintenance ExecWait",
  );
  const multiuserInitIdx = templateCode.indexOf("!insertmacro MULTIUSER_INIT");
  const onInitHookIdx = templateCode.indexOf("!insertmacro NSIS_HOOK_ONINIT\n");
  need(
    onInitHookIdx > multiuserInitIdx && multiuserInitIdx >= 0,
    "installer.nsi must validate existing installs in .onInit after MULTIUSER_INIT",
  );
  need(code.includes("!macro NSIS_HOOK_ONINIT"), "hooks.nsh lacks NSIS_HOOK_ONINIT");
  const onInitEarlyIdx = templateCode.indexOf("!insertmacro NSIS_HOOK_ONINIT_EARLY");
  const onInitFunctionIdx = templateCode.indexOf("Function .onInit");
  need(
    onInitEarlyIdx > onInitFunctionIdx && onInitEarlyIdx < multiuserInitIdx,
    "installer.nsi must run the elevation gate in .onInit before MULTIUSER_INIT",
  );
  need(code.includes("!macro NSIS_HOOK_ONINIT_EARLY"), "hooks.nsh lacks NSIS_HOOK_ONINIT_EARLY");
  need(code.includes("!macro CCS_REQUIRE_WEBVIEW2_RUNTIME"), "hooks.nsh lacks the WebView2 runtime pre-check");
  need(
    code.includes("{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}") && code.includes("developer.microsoft.com/en-us/microsoft-edge/webview2/"),
    "WebView2 pre-check must use the documented EdgeUpdate client keys and link Microsoft guidance",
  );
  need(
    code.includes('HKLM "SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"'),
    "WebView2 pre-check must read the 64-bit-view machine client key",
  );
  need(
    code.includes('"0.0.0.0"'),
    "WebView2 pre-check must reject the zero pv version",
  );
  const webviewCheckIdx = code.indexOf("!macro CCS_REQUIRE_WEBVIEW2_RUNTIME");
  const earlyMacroIdx = code.indexOf("!macro NSIS_HOOK_ONINIT_EARLY");
  need(
    webviewCheckIdx >= 0 && webviewCheckIdx < earlyMacroIdx,
    "WebView2 runtime check must be defined for the early .onInit gate",
  );
  const earlyBody = code.slice(earlyMacroIdx, code.indexOf("!macroend", earlyMacroIdx));
  need(
    earlyBody.indexOf("SetErrorLevel 740") >= 0
      && earlyBody.indexOf("SetErrorLevel 740") < earlyBody.indexOf("CCS_REQUIRE_WEBVIEW2_RUNTIME"),
    "silent unelevated AllUsers installs must exit 740 before the WebView2 preflight",
  );
  need(
    templateCode.includes("QuietUninstallString") && templateCode.includes("/S _?=$INSTDIR"),
    "QuietUninstallString must use the quoted installed uninstaller with /S and _?= install dir",
  );
  need(code.includes("!macro CCS_DETECT_ELEVATION"), "hooks.nsh lacks token elevation detection");
  need(code.includes("GetTokenInformation") && code.includes("i 20"), "elevation detection must read TokenElevation (class 20)");
  need(code.includes("Run the installer without administrator rights"), "elevated CurrentUser refusal must explain how to install per-user");
  need(!code.includes('$R9 = "'), "mode sentinels must use string comparison, never numeric equality");
  need(
    code.includes("showing install-mode page to a standard token"),
    "standard tokens must be offered the install-mode page",
  );
  need(code.includes('ExecShell "runas"'), "AllUsers relaunch must restart elevated via runas");
  need(!code.includes("ExecShellWait") && !templateCode.includes("ExecShellWait"), "relaunches must not wait for the child exit code");
  need(code.includes("SetErrorLevel 740"), "silent AllUsers runs must exit 740 instead of relaunching");
  need(code.includes("/CCSReloaded"), "elevated relaunch must carry the single-relaunch marker");
  need(
    templateCode.includes("!define MULTIUSER_EXECUTIONLEVEL User"),
    "template must start at user execution level so CurrentUser never runs elevated",
  );
  need(
    !templateCode.includes("MULTIUSER_EXECUTIONLEVEL Highest"),
    "template must not request Highest execution level",
  );
  need(
    templateCode.includes("!define MULTIUSER_PAGE_CUSTOMFUNCTION_LEAVE CCS_ModePageLeave"),
    "template must gate the install-mode page leave on elevation",
  );
  const modePageIdx = templateCode.indexOf("!insertmacro MULTIUSER_PAGE_INSTALLMODE");
  const modeLeaveDefineIdx = templateCode.indexOf("MULTIUSER_PAGE_CUSTOMFUNCTION_LEAVE");
  need(
    modeLeaveDefineIdx >= 0 && modeLeaveDefineIdx < modePageIdx,
    "install-mode page leave gate must be defined before the mode page",
  );
  need(templateCode.includes("Function CCS_ModePageLeave"), "template lacks CCS_ModePageLeave");
  need(templateCode.includes("NSIS_HOOK_UNONINIT_ELEVATION"), "template must elevate AllUsers uninstalls in un.onInit");
  need(code.includes("!macro NSIS_HOOK_UNONINIT_ELEVATION"), "hooks.nsh lacks NSIS_HOOK_UNONINIT_ELEVATION");
  const unMacroIdx = code.indexOf("!macro NSIS_HOOK_UNONINIT_ELEVATION");
  const unMacro = code.slice(unMacroIdx, code.indexOf("!macroend", unMacroIdx));
  need(
    unMacro.includes("Run the uninstaller from Settings, Apps"),
    "uninstaller elevation refusal must direct users to Settings, Apps",
  );
  need(
    unMacro.includes('ExecShell "runas" "$CCSMachineUninstallPath"'),
    "uninstaller elevation must relaunch only the verified installed uninstaller",
  );
  need(
    !unMacro.includes('ExecShell "runas" "$EXEPATH"'),
    "uninstaller elevation must never relaunch this executable by path",
  );
  need(
    unMacro.includes("CCS_VALIDATE_ANCESTOR_CHAIN"),
    "uninstaller elevation must validate every ancestor of the machine install directory",
  );
  need(
    unMacro.includes("SetErrorLevel 740"),
    "silent machine uninstalls must exit 740 instead of relaunching",
  );
  need(
    code.includes("!macro CCS_TRY_FINAL_PATH") && unMacro.includes("CCS_TRY_FINAL_PATH"),
    "machine scope must bind by canonical final paths from opened handles",
  );
  need(
    unMacro.includes("CCSIsBoundMachine") && unMacro.includes("$CCSFlagReloaded"),
    "machine scope must require image binding and read the reload marker from the original command line",
  );
  const unOnInitIdx = templateCode.indexOf("Function un.onInit");
  const unSetContextIdx = templateCode.indexOf("!insertmacro SetContext", unOnInitIdx);
  const unHookIdx = templateCode.indexOf("NSIS_HOOK_UNONINIT_ELEVATION", unOnInitIdx);
  const unUninitIdx = templateCode.indexOf("MULTIUSER_UNINIT", unOnInitIdx);
  need(
    unSetContextIdx > unOnInitIdx && unHookIdx > unSetContextIdx && unUninitIdx > unHookIdx,
    "un.onInit must set the registry view before the elevation gate, which runs before MULTIUSER_UNINIT",
  );
  const markIdx = templateCode.indexOf("!insertmacro CCS_MARK_RESTART_PENDING");
  const laterDeleteIdx = templateCode.indexOf('Delete /REBOOTOK "$INSTDIR\\uninstall.exe"');
  need(
    markIdx > templateCode.indexOf("!insertmacro NSIS_HOOK_POSTUNINSTALL") && laterDeleteIdx > markIdx,
    "a delete that waits for a restart must be marked first, after everything else in the section",
  );
  need(
    validateExistingBody.includes("CCS_REFUSE_PENDING_RESTART") && preInstallBody.includes("CCS_REFUSE_PENDING_RESTART"),
    "an all-users install must wait for the restart that deletes the earlier uninstaller",
  );
  for (const call of ["Call PageReinstall\n", "Call PageLeaveReinstall\n"]) {
    need(
      templateCode.includes(`!insertmacro CCS_PREPARE_CHILD_UNINSTALLER\n  ${call}`),
      "the maintenance page must prepare the environment before it can run the previous uninstaller",
    );
  }
  need(!/RmDir\s+\/r\b/i.test(templateCode), "installer.nsi must never delete a folder tree");
  // NSIS does not read \" as an escape, so such a string ends early without an error.
  need(!/(^|\s)"\\"/m.test(code + templateCode), 'NSIS strings must escape quotes as $\\", not \\"');
  const scopeIdx = templateCode.indexOf("Call un.MultiUser.InstallMode.AllUsers", unUninitIdx);
  need(
    scopeIdx > unUninitIdx && templateCode.lastIndexOf('$CCSIsMachineScope == "1"', scopeIdx) > unUninitIdx,
    "the scope bound to the running image must be set after MULTIUSER_UNINIT",
  );
  for (const name of ["Function .onInit", "Function un.onInit"]) {
    const start = templateCode.indexOf(name);
    const temp = templateCode.indexOf('UnsafeStrCpy $TEMP "$WINDIR\\Temp"', start);
    const firstMacro = templateCode.indexOf("!insertmacro", start);
    need(temp > start && temp < firstMacro, `${name} must leave the user's TEMP before the first plug-in call`);
  }
  const fixtureSource = readFileSync(fileURLToPath(import.meta.url), "utf8");
  need(fixtureSource.includes("function runInstaller"), "fixture must run the installer through the wrapper helper");
  need(
    fixtureSource.includes("runAsPerUser") && fixtureSource.includes("LoadUserProfile"),
    "fixture must launch per-user scenarios as a disposable standard user with a loaded profile",
  );
  need(
    fixtureSource.includes("elevated: /CurrentUser refused"),
    "fixture must cover the elevated CurrentUser refusal case",
  );

  // Hooks: switch off Tauri's bundled delete block for all modes and guard registry cleanup by UpdateMode.
  const pre = at("!macro NSIS_HOOK_PREUNINSTALL");
  const preEnd = at("!macroend", pre);
  const preBody = code.slice(pre, preEnd);
  need(preBody.includes('!if "${BUNDLEID}" != "${CCS_DATA_DIR}"'), "PREUNINSTALL lacks the identifier assertion");
  need(preBody.includes("StrCpy $DeleteAppDataCheckboxState 0"), "PREUNINSTALL does not clear $DeleteAppDataCheckboxState");

  const post = at("!macro NSIS_HOOK_POSTUNINSTALL");
  const postEnd = at("!macroend", post);
  const postBody = code.slice(post, postEnd);
  need(postBody.includes('${If} $CCSFlagUpdate == "0"'), "POSTUNINSTALL lacks the captured update-flag guard");

  const langPath = join(tauriDir, "windows/english.nsh");
  need(existsSync(langPath), "windows/english.nsh is missing");
  const langSource = readFileSync(langPath, "utf8");
  need(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(langSource), "english.nsh must be plain ASCII");
  need(!langSource.includes("{{") && !langSource.includes("}}"), "english.nsh must not contain unexpanded template braces");
  for (const key of REQUIRED_LANG_STRINGS) {
    need(
      new RegExp(`^LangString\\s+${key}\\s+\\$\\{LANG_ENGLISH\\}\\s+"[^"]+"`, "m").test(langSource),
      `english.nsh lacks LangString ${key}`,
    );
  }
  const deleteLine = langSource
    .split(/\r?\n/)
    .find((line) => /^LangString\s+deleteAppData\s+\$\{LANG_ENGLISH\}\s+/.test(line));
  need(deleteLine, "english.nsh lacks deleteAppData");
  need(!deleteLine.includes("Delete the application data"), "english.nsh still uses misleading deleteAppData wording");
  need(deleteLine.includes("cache is preserved"), "english.nsh deleteAppData must state that cache is preserved");

  console.log("Uninstall safety source ok: fail-closed hooks, reworded checkbox, no RmDir, no process, no folder variables");
}

// What the uninstaller exits with when it refuses, apart from 740 and a crash.
const REFUSED = 5;

// Fixture helpers. Walks with lstat and never follows a link.
const probe = (path) => lstatSync(path, { throwIfNoEntry: false });
const isLink = (stat) => stat.isSymbolicLink();

function removeTree(path) {
  const stat = probe(path);
  if (!stat) return;
  if (isLink(stat)) {
    // A junction or link is removed itself. Its target is never read.
    try { unlinkSync(path); } catch { rmdirSync(path); }
    return;
  }
  if (stat.isDirectory()) {
    for (const name of readdirSync(path)) removeTree(join(path, name));
    rmdirSync(path);
  } else {
    chmodSync(path, 0o666);
    unlinkSync(path);
  }
}

function put(path, text) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
}

function run(program, args, label, timeout = 180000) {
  const result = spawnSync(program, args, { encoding: "utf8", timeout, windowsHide: true });
  need(result.status === 0, `${label} failed (status ${result.status}, signal ${result.signal}, error ${result.error?.message ?? "none"}): ${result.stdout ?? ""}${result.stderr ?? ""}`);
}

// Installer runs go through these wrappers so failures carry the captured
// stdout/stderr. The installer itself only DetailPrints its stages (no file
// logging from an elevated installer), so there is no stage log to read.
function execInstaller(installer, args, label, timeout = 180000) {
  const result = spawnSync(installer, args, { encoding: "utf8", timeout, windowsHide: true });
  return { result };
}
function runInstaller(installer, args, label, timeout = 180000) {
  const { result } = execInstaller(installer, args, label, timeout);
  need(
    result.status === 0,
    `${label} failed (status ${result.status}, signal ${result.signal}, error ${result.error?.message ?? "none"}): ${result.stdout ?? ""}${result.stderr ?? ""}`,
  );
  return result;
}

// Per-user scenarios run under a disposable standard account created inside
// this fixture (see setupPerUser in verifyFixture). The hosted runner's own
// token is elevated, and the installer refuses CurrentUser mode while
// elevated, so per-user installs must start with a standard token. The
// fresh AllUsers install also starts as the standard user to exercise the
// elevated relaunch inside the installer.

function regExists(key) {
  const result = spawnSync("reg.exe", ["query", key], { encoding: "utf8", windowsHide: true });
  return result.status === 0;
}

function quotePs(value) {
  return `'${value.replaceAll("'", "''")}'`;
}

function runUninstallerUnquoted(program, argString, label, timeout = 180000) {
  const script = `$p = Start-Process -FilePath ${quotePs(program)} -ArgumentList ${quotePs(argString)} -Wait -PassThru; exit $p.ExitCode`;
  run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], label, timeout);
}

function verifyCheckAdminRetry(exe, expectedEnabled, label) {
  const result = spawnSync(exe, ["--check-admin-retry"], {
    encoding: "utf8",
    timeout: 30000,
    windowsHide: true,
  });
  const expectedExit = expectedEnabled ? 0 : 3;
  need(
    result.status === expectedExit,
    `${label}: --check-admin-retry exited ${result.status}, expected ${expectedExit}: ${result.stdout ?? ""}${result.stderr ?? ""}`,
  );
  const payload = JSON.parse((result.stdout ?? "").trim());
  need(
    payload.retry_enabled === expectedEnabled,
    `${label}: expected retry_enabled=${expectedEnabled}, got ${JSON.stringify(payload)}`,
  );
  if (!expectedEnabled) {
    need(
      typeof payload.reason === "string" && payload.reason.length > 0,
      `${label}: expected non-empty disable reason in ${JSON.stringify(payload)}`,
    );
  }
}

function verifyPerMachineInstallAcls(installRoot, exePath, elevatePath, uninstallPath) {
  const script = `
    $ErrorActionPreference = 'Stop'
    $trusted = @('S-1-5-32-544', 'S-1-5-18', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $allowedSids = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-32-545', 'S-1-15-2-1', 'S-1-15-2-2')
    $denyMask = [int64](
      0x40000000L -bor
      0x10000000L -bor
      [int64][System.Security.AccessControl.FileSystemRights]::Write -bor
      [int64][System.Security.AccessControl.FileSystemRights]::Delete -bor
      [int64][System.Security.AccessControl.FileSystemRights]::DeleteSubdirectoriesAndFiles -bor
      [int64][System.Security.AccessControl.FileSystemRights]::ChangePermissions -bor
      [int64][System.Security.AccessControl.FileSystemRights]::TakeOwnership
    )
    foreach ($item in @(${quotePs(installRoot)}, ${quotePs(exePath)}, ${quotePs(elevatePath)}, ${quotePs(uninstallPath)})) {
      $acl = Get-Acl -LiteralPath $item
      if (-not $acl.AreAccessRulesProtected) {
        throw "Expected protected DACL on $($item)"
      }
      $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
      if ($owner -notin $trusted) {
        throw "Untrusted owner on $($item): $owner"
      }
      foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        $inheritOnly = ([int]$rule.PropagationFlags -band [int][System.Security.AccessControl.PropagationFlags]::InheritOnly) -ne 0
        if ($inheritOnly) { continue }
        $sid = $rule.IdentityReference.Value
        if ($sid -notin $allowedSids) {
          throw "Unexpected ACE SID retained on $($item): sid=$sid type=$($rule.AccessControlType)"
        }
        if ($rule.AccessControlType -ne [System.Security.AccessControl.AccessControlType]::Allow) { continue }
        if ($sid -notin $trusted -and (([int64]$rule.FileSystemRights -band $denyMask) -ne 0)) {
          $maskHex = '0x{0:X}' -f ([int64]$rule.FileSystemRights -band 0xFFFFFFFFL)
          throw "Non-admin writable/control ACE on $($item): sid=$sid rights=$maskHex"
        }
      }
    }
  `;
  run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], "per-machine: verify ACLs");
}

function verifyFixture(installer) {
  // Never touch a developer machine. This must be a GitHub-hosted Windows runner.
  need(
    process.platform === "win32" && process.env.GITHUB_ACTIONS === "true" && process.env.RUNNER_OS === "Windows" &&
      process.env.RUNNER_ENVIRONMENT === "github-hosted" && process.env.USERNAME === "runneradmin" &&
      process.env.CCS_HOSTED_DISPOSABLE_FIXTURE === "1",
    "Refusing to run: the uninstall fixture only runs on a GitHub-hosted disposable Windows runner",
  );
  const { RUNNER_TEMP: temp, LOCALAPPDATA: local, APPDATA: roaming } = process.env;
  need(temp && local && roaming && existsSync(installer), "RUNNER_TEMP, LOCALAPPDATA, APPDATA and the installer must exist");
  const base = join(temp, "ccs-uninstall-fixture");
  const installDir = join(base, "install");
  need(![base, installDir].some((path) => /\s/.test(path)), "Fixture paths must not contain spaces because /D= and _?= are unquoted");
  const programFiles = process.env.ProgramFiles || "C:\\Program Files";
  const perMachineDir = join(programFiles, "Clean Code Shit");
  const owned = join(local, OWNED);
  const sibling = join(local, `${OWNED}.keep`);
  const ownedRoaming = join(roaming, OWNED);
  for (const path of [base, perMachineDir, owned, sibling, ownedRoaming]) need(!probe(path), `${path} already exists on this runner`);
  need(!regExists(REG_KEY), `${REG_KEY} already exists on this runner`);
  need(!regExists(HKLM_REG_KEY), `${HKLM_REG_KEY} already exists on this runner`);
  mkdirSync(base);

  const skipped = [];
  const created = [];

  // Disposable standard account for per-user scenarios. Created and removed
  // inside this fixture run only (the runner is disposable).
  const perUserName = `ccs-ci-${globalThis.crypto.randomUUID().replaceAll("-", "").slice(0, 8)}`;
  const perUserPassword = `Cc1!${globalThis.crypto.randomUUID().replaceAll("-", "")}`;
  let perUserSid = "";
  let perUserProfile = "";
  let perUserOwned = owned;
  let perUserSibling = sibling;
  let perUserRoaming = ownedRoaming;

  function perUserRegKey() {
    return `HKU\\${perUserSid}\\Software\\cleancodeshit\\Clean Code Shit`;
  }
  function perUserLaunchScript(program, args, timeout = 180000) {
    // .NET ProcessStartInfo with LoadUserProfile mirrors the Rust CI
    // fixture: plain Start-Process -Credential does not load the profile
    // hive, so per-user HKCU writes would land in the default hive.
    return [
      `$pw = ConvertTo-SecureString '${perUserPassword}' -AsPlainText -Force`,
      `$si = [System.Diagnostics.ProcessStartInfo]::new('${program}')`,
      `$si.Arguments = '${args.join(" ")}'`,
      `$si.UserName = '${perUserName}'`,
      `$si.Password = $pw`,
      `$si.Domain = '.'`,
      `$si.LoadUserProfile = $true`,
      `$si.UseShellExecute = $false`,
      `$si.WorkingDirectory = 'C:\\'`,
      `$p = [System.Diagnostics.Process]::Start($si)`,
      `if (-not $p.WaitForExit(${timeout})) { $p.Kill(); exit 124 }`,
      `exit $p.ExitCode`,
    ].join("; ");
  }
  function runAsPerUser(program, args, label, timeout = 180000) {
    const script = perUserLaunchScript(program, args, timeout);
    run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], label, timeout + 60000);
  }
  function withPerUserHiveLoaded(fn) {
    // The disposable hive is loaded only while a credentialed process runs,
    // and unloads when it exits. Load NTUSER.DAT directly so the runner can
    // query what the installer persisted, then unload it again. Shortly
    // after a credentialed process exits the hive may still be unloading
    // (reg load fails) or still loaded (reg load fails differently), so
    // probe for an already-loaded hive and retry the load briefly.
    const ntuser = join(perUserProfile, "NTUSER.DAT");
    if (!perUserSid || !existsSync(ntuser)) return undefined;
    for (let attempt = 0; attempt < 60; attempt++) {
      const loaded = spawnSync("reg.exe", ["load", `HKU\\${perUserSid}`, ntuser], {
        encoding: "utf8",
        windowsHide: true,
      });
      if (loaded.status === 0) {
        try {
          return fn();
        } finally {
          spawnSync("reg.exe", ["unload", `HKU\\${perUserSid}`], { encoding: "utf8", windowsHide: true });
        }
      }
      const probe = spawnSync("reg.exe", ["query", `HKU\\${perUserSid}`], {
        encoding: "utf8",
        windowsHide: true,
      });
      if (probe.status === 0) return fn();
      spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Milliseconds 250"], {
        encoding: "utf8",
        windowsHide: true,
      });
    }
    return undefined;
  }
  function regExistsPerUser() {
    const found = withPerUserHiveLoaded(
      () => spawnSync("reg.exe", ["query", perUserRegKey()], { encoding: "utf8", windowsHide: true }).status === 0,
    );
    return found === true;
  }
  // Right after a credentialed process exits, Windows may still be
  // unloading that account's profile hive, and a read in that window can
  // miss a key the process wrote before it exited. Checks that a key must be
  // present poll for it for a bounded time; a key that never appears still
  // fails. Checks that a key must be absent do not use this.
  function perUserKeyPresent(timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      if (regExistsPerUser()) return true;
      if (Date.now() >= deadline) return false;
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
    }
  }
  function perUserHiveDump() {
    const dump = withPerUserHiveLoaded(() => {
      const a = spawnSync("reg.exe", ["query", `HKU\\${perUserSid}\\Software\\cleancodeshit`, "/s"], {
        encoding: "utf8",
        windowsHide: true,
      });
      const b = spawnSync(
        "reg.exe",
        ["query", `HKU\\${perUserSid}\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit`, "/s"],
        { encoding: "utf8", windowsHide: true },
      );
      const m = spawnSync("reg.exe", ["query", HKLM_REG_KEY, "/s"], {
        encoding: "utf8",
        windowsHide: true,
      });
      return `${a.stdout ?? ""}${a.stderr ?? ""}\n${b.stdout ?? ""}${b.stderr ?? ""}\nHKLM:\n${m.stdout ?? ""}${m.stderr ?? ""}`;
    });
    return dump ?? "(disposable hive could not be loaded for dump)";
  }
  function setupPerUser() {
    const createScript = `$pw = ConvertTo-SecureString '${perUserPassword}' -AsPlainText -Force; $u = New-LocalUser -Name '${perUserName}' -Password $pw -PasswordNeverExpires -AccountNeverExpires; $u.SID.Value`;
    const createdUser = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", createScript], {
      encoding: "utf8",
      windowsHide: true,
    });
    need(createdUser.status === 0, `per-user: could not create the disposable account: ${createdUser.stdout ?? ""}${createdUser.stderr ?? ""}`);
    perUserSid = (createdUser.stdout ?? "").trim().split(/\r?\n/).filter(Boolean).pop() ?? "";
    need(/^S-1-/.test(perUserSid), `per-user: could not read the disposable account SID`);
    run("icacls.exe", [base, "/grant", `*${perUserSid}:(OI)(CI)(M)`], "per-user: grant fixture base access");
    // First credentialed launch creates the profile and loads its hive.
    runAsPerUser("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "exit 0"], "per-user: create profile");
    perUserProfile = `C:\\Users\\${perUserName}`;
    if (!probe(perUserProfile)) mkdirSync(perUserProfile, { recursive: true });
    run("icacls.exe", [perUserProfile, "/grant", `*${perUserSid}:(OI)(CI)(F)`], "per-user: grant profile access");
    perUserOwned = join(perUserProfile, "AppData", "Local", OWNED);
    perUserSibling = join(perUserProfile, "AppData", "Local", `${OWNED}.keep`);
    perUserRoaming = join(perUserProfile, "AppData", "Roaming", OWNED);
    for (const path of [perUserOwned, perUserSibling, perUserRoaming]) {
      need(!probe(path), `per-user: ${path} already exists in the disposable profile`);
    }
    need(!regExistsPerUser(), "per-user: disposable account registry key already exists");
  }

  function seed(name, { targetIsJunction = false } = {}, paths = {}) {
    const ownedPath = paths.owned ?? owned;
    const siblingPath = paths.sibling ?? sibling;
    const roamingPath = paths.roaming ?? ownedRoaming;
    const outside = join(base, `outside-${name}`);
    put(join(outside, "sentinel.txt"), "outside sentinel");
    put(join(outside, "deep", "sentinel2.txt"), "outside deep sentinel");
    created.push(outside);
    put(join(siblingPath, "sentinel.txt"), "sibling sentinel");
    put(join(roamingPath, "sentinel.txt"), "roaming sentinel");
    created.push(siblingPath, roamingPath);
    if (targetIsJunction) {
      symlinkSync(outside, ownedPath, "junction");
      return outside;
    }
    put(join(ownedPath, "EBWebView", "Default", "Cache", "data.bin"), "cache");
    put(join(ownedPath, "EBWebView", "Default", "readonly.bin"), "readonly");
    chmodSync(join(ownedPath, "EBWebView", "Default", "readonly.bin"), 0o444);
    put(join(ownedPath, "top.txt"), "top");
    symlinkSync(outside, join(ownedPath, "EBWebView", "junction-out"), "junction");
    symlinkSync(join(outside, "deep"), join(ownedPath, "EBWebView", "Default", "junction-deep"), "junction");
    const gone = join(base, `gone-${name}`);
    mkdirSync(gone);
    symlinkSync(gone, join(ownedPath, "dangling"), "junction");
    removeTree(gone);
    for (const [target, link, type] of [
      [outside, join(ownedPath, "symlink-dir"), "dir"],
      [join(outside, "sentinel.txt"), join(ownedPath, "symlink-file"), "file"],
    ]) {
      try { symlinkSync(target, link, type); } catch (error) { skipped.push(`${type} symlink (${error.code})`); }
    }
    return outside;
  }

  function outsideIntact(outside) {
    need(readFileSync(join(outside, "sentinel.txt"), "utf8") === "outside sentinel", "Outside sentinel was changed or removed");
    need(readFileSync(join(outside, "deep", "sentinel2.txt"), "utf8") === "outside deep sentinel", "Outside nested sentinel was changed or removed");
  }

  function untouchedNeighbours(paths = {}) {
    const siblingPath = paths.sibling ?? sibling;
    const roamingPath = paths.roaming ?? ownedRoaming;
    need(readFileSync(join(siblingPath, "sentinel.txt"), "utf8") === "sibling sentinel", "Sibling folder with a longer name was touched");
    need(readFileSync(join(roamingPath, "sentinel.txt"), "utf8") === "roaming sentinel", "Roaming folder was touched");
  }

  function scenario(name, flags, { seedOptions, expectRegistryKept = true, checkRetryDisabled = false } = {}) {
    const paths = { owned: perUserOwned, sibling: perUserSibling, roaming: perUserRoaming };
    removeTree(installDir);
    runAsPerUser(installer, ["/S", "/NS", "/CurrentUser", `/D=${installDir}`], `${name}: install`);
    const exe = join(installDir, "cleancodeshit-desktop.exe");
    const elevateExe = join(installDir, "ccs-elevate.exe");
    need(existsSync(exe) && existsSync(elevateExe) && existsSync(join(installDir, "uninstall.exe")), `${name}: installer did not install all binaries`);
    if (!perUserKeyPresent()) {
      need(false, `${name}: installer did not write ${perUserRegKey()}; disposable hive dump:\n${perUserHiveDump()}`);
    }
    need(!regExists(HKLM_REG_KEY), `${name}: per-user installer unexpectedly wrote ${HKLM_REG_KEY}`);
    if (checkRetryDisabled) {
      verifyCheckAdminRetry(exe, false, `${name}: per-user`);
    }
    const absent = Boolean(seedOptions?.absent);
    const targetIsJunction = Boolean(seedOptions?.targetIsJunction);
    const outside = absent ? null : seed(name, seedOptions, paths);
    const optionalLinks = absent || targetIsJunction ? [] : ["symlink-dir", "symlink-file"]
      .filter((entry) => probe(join(perUserOwned, entry))?.isSymbolicLink());
    runAsPerUser(join(installDir, "uninstall.exe"), [...flags, "/CurrentUser", `_?=${installDir}`], `${name}: uninstall`);
    need(!existsSync(exe) && !existsSync(elevateExe), `${name}: the uninstaller did not run to its end`);
    const isKept = expectRegistryKept ? perUserKeyPresent() : regExistsPerUser();
    if (isKept !== expectRegistryKept) {
      need(
        false,
        `${name}: expected ${perUserRegKey()} to be ${expectRegistryKept ? "kept" : "removed"}; disposable hive dump:\n${perUserHiveDump()}`,
      );
    }
    if (absent) {
      need(!probe(perUserOwned), `${name}: ${perUserOwned} should stay absent`);
    } else if (targetIsJunction) {
      need(probe(perUserOwned)?.isSymbolicLink(), `${name}: target junction ${perUserOwned} was removed or replaced`);
    } else {
      need(readFileSync(join(perUserOwned, "EBWebView", "Default", "Cache", "data.bin"), "utf8") === "cache", `${name}: cache was changed or removed`);
      need(readFileSync(join(perUserOwned, "EBWebView", "Default", "readonly.bin"), "utf8") === "readonly", `${name}: readonly cache file was changed or removed`);
      need(readFileSync(join(perUserOwned, "top.txt"), "utf8") === "top", `${name}: top.txt was changed or removed`);
      need(probe(join(perUserOwned, "EBWebView", "junction-out"))?.isSymbolicLink(), `${name}: junction-out was removed`);
      need(probe(join(perUserOwned, "EBWebView", "Default", "junction-deep"))?.isSymbolicLink(), `${name}: junction-deep was removed`);
      need(probe(join(perUserOwned, "dangling"))?.isSymbolicLink(), `${name}: dangling junction was removed`);
      for (const entry of optionalLinks) {
        need(probe(join(perUserOwned, entry))?.isSymbolicLink(), `${name}: ${entry} was removed`);
      }
    }
    if (outside) outsideIntact(outside);
    if (!absent) untouchedNeighbours(paths);
    console.log(`ok ${name} (${flags.join(" ")})`);
    // Start at each fixture root so removeTree can check it before descending.
    for (const path of [perUserOwned, ...created, installDir]) removeTree(path);
    created.length = 0;
  }

  try {
    // Elevated plus /CurrentUser must be refused in .onInit before any
    // registry write, stock maintenance (which would run the HKCU
    // UninstallString with the elevated token), or extraction. The decoy
    // HKCU uninstall command proves maintenance never ran: its marker must
    // stay absent and both seeded registry values must be unchanged.
    const elevatedDecoyKey = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit";
    const elevatedDecoyMarker = join(base, "elevated-currentuser-decoy-ran.txt");
    run(
      "reg.exe",
      ["add", elevatedDecoyKey, "/v", "UninstallString", "/t", "REG_SZ", "/d", `cmd.exe /c echo ran>"${elevatedDecoyMarker}"`, "/f"],
      "elevated refusal: seed decoy HKCU uninstall command",
    );
    run(
      "reg.exe",
      ["add", REG_KEY, "/ve", "/t", "REG_SZ", "/d", installDir, "/f"],
      "elevated refusal: seed decoy HKCU install location",
    );
    const elevatedRefused = spawnSync(installer, ["/S", "/NS", "/CurrentUser", `/D=${installDir}`], {
      encoding: "utf8",
      windowsHide: true,
    });
    need(
      elevatedRefused.status !== 0,
      `elevated: /CurrentUser refused case unexpectedly succeeded (${elevatedRefused.status})`,
    );
    need(!existsSync(elevatedDecoyMarker), "elevated: /CurrentUser refusal still ran the decoy HKCU uninstaller");
    need(!probe(installDir), "elevated: /CurrentUser refusal still created the install directory");
    need(!regExists(HKLM_REG_KEY), "elevated: /CurrentUser refusal still wrote the HKLM key");
    const decoyQuery = spawnSync("reg.exe", ["query", elevatedDecoyKey, "/v", "UninstallString"], { encoding: "utf8", windowsHide: true });
    need(
      decoyQuery.status === 0 && (decoyQuery.stdout ?? "").includes("elevated-currentuser-decoy-ran.txt"),
      "elevated: /CurrentUser refusal changed the seeded HKCU UninstallString",
    );
    const locationQuery = spawnSync("reg.exe", ["query", REG_KEY], { encoding: "utf8", windowsHide: true });
    need(
      locationQuery.status === 0 && (locationQuery.stdout ?? "").includes(installDir),
      "elevated: /CurrentUser refusal changed the seeded HKCU install location",
    );
    spawnSync("reg.exe", ["delete", elevatedDecoyKey, "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", REG_KEY, "/f"], { windowsHide: true });
    console.log("ok elevated-currentuser-refused (/CurrentUser)");

    setupPerUser();

    scenario("silent", ["/S"], { expectRegistryKept: true, checkRetryDisabled: true });
    scenario("silent-deleteappdata", ["/S", "/DELETEAPPDATA"], { expectRegistryKept: false });
    scenario("passive", ["/P"], { expectRegistryKept: true });
    scenario("passive-deleteappdata", ["/P", "/DELETEAPPDATA"], { expectRegistryKept: false });
    scenario("update", ["/S", "/UPDATE"], { expectRegistryKept: true });
    scenario("update-deleteappdata", ["/S", "/UPDATE", "/DELETEAPPDATA"], { expectRegistryKept: true });
    scenario("target-is-junction", ["/S"], { seedOptions: { targetIsJunction: true }, expectRegistryKept: true });
    scenario("target-absent", ["/S"], { seedOptions: { absent: true }, expectRegistryKept: true });

    // A silent per-user install with a registered machine install present
    // must stay per-user: no elevation request (which would flip the mode
    // to AllUsers via the appended flag) and no writes to the machine keys
    // or Program Files. The sentinel-string comparison in the elevation
    // gate is what decides this; numeric comparison would treat the
    // sentinel as 0 and relaunch.
    const restartKey = "HKLM\\Software\\cleancodeshit-restart-pending";
    const registeredMachineKey = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit";
    run(
      "reg.exe",
      ["add", registeredMachineKey, "/v", "UninstallString", "/t", "REG_SZ", "/d", `${perMachineDir}\\uninstall.exe`, "/f"],
      "registered-machine: seed machine uninstall command",
    );
    run(
      "reg.exe",
      ["add", registeredMachineKey, "/v", "AllUsers", "/t", "REG_SZ", "/d", "1", "/f"],
      "registered-machine: seed machine install mode",
    );
    run(
      "reg.exe",
      ["add", HKLM_REG_KEY, "/ve", "/t", "REG_SZ", "/d", perMachineDir, "/f"],
      "registered-machine: seed machine install location",
    );
    removeTree(installDir);
    runAsPerUser(installer, ["/S", "/NS", "/CurrentUser", `/D=${installDir}`], "registered-machine: silent per-user install");
    need(
      existsSync(join(installDir, "cleancodeshit-desktop.exe")),
      "registered-machine: silent per-user install did not install into the /D directory",
    );
    need(!probe(perMachineDir), "registered-machine: silent per-user install wrote into Program Files");
    need(perUserKeyPresent(), "registered-machine: silent per-user install did not write the per-user key");
    const machineModeQuery = spawnSync("reg.exe", ["query", registeredMachineKey, "/v", "AllUsers"], { encoding: "utf8", windowsHide: true });
    need(
      machineModeQuery.status === 0 && (machineModeQuery.stdout ?? "").includes("1"),
      "registered-machine: silent per-user install changed the machine install mode value",
    );
    runAsPerUser(join(installDir, "uninstall.exe"), ["/S", "/CurrentUser", `_?=${installDir}`], "registered-machine: silent per-user uninstall");
    need(!existsSync(join(installDir, "cleancodeshit-desktop.exe")), "registered-machine: per-user uninstaller did not run to its end");
    spawnSync("reg.exe", ["delete", registeredMachineKey, "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", HKLM_REG_KEY, "/f"], { windowsHide: true });
    removeTree(installDir);
    console.log("ok registered-machine-silent-currentuser (/CurrentUser)");

    // Pre-install fail-closed check: a pre-planted junction at the per-machine
    // target must abort before any binary extraction or uninstaller creation.
    spawnSync("reg.exe", ["delete", REG_KEY, "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", HKLM_REG_KEY, "/f"], { windowsHide: true });
    removeTree(perMachineDir);
    const junctionSink = join(base, "pm-junction-sink");
    mkdirSync(junctionSink, { recursive: true });
    symlinkSync(junctionSink, perMachineDir, "junction");
    const { result: blockedInstall } = execInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: junction-blocked install");
    need(
      blockedInstall.status !== 0,
      `per-machine: installer unexpectedly succeeded over pre-planted junction (${blockedInstall.status})`,
    );
    need(
      !existsSync(join(junctionSink, "cleancodeshit-desktop.exe"))
        && !existsSync(join(junctionSink, "ccs-elevate.exe"))
        && !existsSync(join(junctionSink, "uninstall.exe")),
      "per-machine: installer wrote binaries through pre-planted junction before aborting",
    );
    need(!regExists(HKLM_REG_KEY), "per-machine: aborted pre-install still wrote HKLM key");
    removeTree(perMachineDir);
    removeTree(junctionSink);

    // Fresh per-machine install in Program Files. The runner token is
    // elevated, so the installer inherits elevation directly; the
    // unelevated-relaunch path needs interactive UAC credential entry and
    // cannot run unattended here.
    runInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: fresh install");
    const pmExe = join(perMachineDir, "cleancodeshit-desktop.exe");
    const pmElevateExe = join(perMachineDir, "ccs-elevate.exe");
    const pmUninstallExe = join(perMachineDir, "uninstall.exe");
    need(
      existsSync(pmExe) && existsSync(pmElevateExe) && existsSync(pmUninstallExe),
      "per-machine: installer did not install all binaries into Program Files",
    );
    need(regExists(HKLM_REG_KEY), `per-machine: installer did not write ${HKLM_REG_KEY}`);
    need(!regExists(REG_KEY), `per-machine: installer unexpectedly wrote ${REG_KEY}`);
    verifyPerMachineInstallAcls(perMachineDir, pmExe, pmElevateExe, pmUninstallExe);
    run(
      process.execPath,
      [join(dirname(fileURLToPath(import.meta.url)), "verify-elevate-pe.mjs"), "--forbid-ci-autoconfirm", pmElevateExe],
      "per-machine: verify installed ccs-elevate PE",
    );
    verifyCheckAdminRetry(pmExe, true, "per-machine /ALLUSERS fresh");

    // Seed explicit unsafe ACEs onto the installed Program Files directory and
    // elevated helper. Verify runtime check fails closed AND verify both silent
    // (/S) and passive (/P) installers refuse the untrusted existing tree
    // without executing uninstallers or migrating/resetting permissions.
    run(
      "icacls.exe",
      [perMachineDir, "/grant", "*S-1-1-0:(M)", "*S-1-5-32-545:(W)"],
      "per-machine: seed unsafe explicit dir ACEs",
    );
    run(
      "icacls.exe",
      [pmElevateExe, "/grant", "*S-1-1-0:(M)", "*S-1-5-32-545:(W)"],
      "per-machine: seed unsafe explicit exe ACEs",
    );
    verifyCheckAdminRetry(pmExe, false, "per-machine unsafe ACL refuses retry");

    const { result: refusedSilent } = execInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: silent install over untrusted tree");
    need(
      refusedSilent.status !== 0,
      `per-machine: silent installer migrated/accepted untrusted tree (${refusedSilent.status})`,
    );
    const { result: refusedPassive } = execInstaller(installer, ["/P", "/NS", "/AllUsers"], "per-machine: passive install over untrusted tree");
    need(
      refusedPassive.status !== 0,
      `per-machine: passive installer executed/accepted untrusted tree (${refusedPassive.status})`,
    );
    verifyCheckAdminRetry(pmExe, false, "per-machine untrusted tree remained untouched after refusal");

    // Re-establish clean fresh per-machine installation, verify spoofed
    // UninstallString refusal on passive maintenance (/P), then exercise real
    // trusted passive reinstall (/P) and trusted silent upgrade (/S).
    removeTree(perMachineDir);
    spawnSync("reg.exe", ["delete", HKLM_REG_KEY, "/f"], { windowsHide: true });
    runInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: fresh reinstall after untrusted refusal");
    verifyPerMachineInstallAcls(perMachineDir, pmExe, pmElevateExe, pmUninstallExe);

    const originalUninst = spawnSync("reg.exe", ["query", registeredMachineKey, "/v", "UninstallString"], {
      encoding: "utf8",
      windowsHide: true,
    });
    need(originalUninst.status === 0, "per-machine: expected HKLM UninstallString");
    const decoyMarker = join(base, "spoofed-uninstaller-ran.txt");
    run(
      "reg.exe",
      ["add", registeredMachineKey, "/v", "UninstallString", "/t", "REG_SZ", "/d", `cmd.exe /c echo pwned>"${decoyMarker}"`, "/f"],
      "per-machine: poison UninstallString for maintenance refusal test",
    );
    const { result: refusedSpoofedPassive } = execInstaller(installer, ["/P", "/NS", "/AllUsers"], "per-machine: passive maintenance with spoofed UninstallString");
    need(
      refusedSpoofedPassive.status !== 0 && !existsSync(decoyMarker),
      "per-machine: passive maintenance executed spoofed UninstallString",
    );
    run(
      "reg.exe",
      ["add", registeredMachineKey, "/v", "UninstallString", "/t", "REG_SZ", "/d", `"${pmUninstallExe}"`, "/f"],
      "per-machine: restore genuine UninstallString",
    );

    // An install that was cut short leaves files that only inherit the
    // protected entries of the install directory. That is safe to repair.
    for (const file of [pmExe, pmElevateExe, pmUninstallExe]) {
      run("icacls.exe", [file, "/reset"], "per-machine: leave only inherited entries on an installed file");
    }
    runInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: repair after an interrupted install");
    verifyPerMachineInstallAcls(perMachineDir, pmExe, pmElevateExe, pmUninstallExe);
    console.log("ok interrupted-install-repaired (inherited entries)");

    runInstaller(installer, ["/P", "/NS", "/AllUsers"], "per-machine: trusted passive maintenance reinstall (/P)");
    verifyPerMachineInstallAcls(perMachineDir, pmExe, pmElevateExe, pmUninstallExe);
    need(!regExists(restartKey), "per-machine: maintenance left a delete for the restart that would hit the new uninstaller");
    verifyCheckAdminRetry(pmExe, true, "per-machine /ALLUSERS after passive maintenance");

    runInstaller(installer, ["/S", "/NS", "/AllUsers"], "per-machine: trusted silent upgrade (/S)");
    verifyPerMachineInstallAcls(perMachineDir, pmExe, pmElevateExe, pmUninstallExe);
    verifyCheckAdminRetry(pmExe, true, "per-machine /ALLUSERS after silent upgrade");

    // An uninstaller copy outside Program Files must never be relaunched
    // elevated by path. With the installed uninstaller absent, the copy
    // refuses (Settings guidance) and does nothing at all.
    const outsideUninstallCopy = join(base, "outside-uninstall.exe");
    copyFileSync(pmUninstallExe, outsideUninstallCopy);
    unlinkSync(pmUninstallExe);
    const outsideScript = perUserLaunchScript(outsideUninstallCopy, ["/S", "/AllUsers", `_?=${perMachineDir}`]);
    const outsideResult = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", outsideScript], {
      encoding: "utf8",
      timeout: 180000,
      windowsHide: true,
    });
    need(
      outsideResult.status === REFUSED,
      `per-machine: uninstaller copy outside Program Files was not refused as such (${outsideResult.status})`,
    );
    need(existsSync(pmExe), "per-machine: uninstaller copy outside Program Files removed installed binaries");
    need(!existsSync(pmUninstallExe), "per-machine: uninstaller copy outside Program Files requested elevation or recreated the installed uninstaller");
    copyFileSync(outsideUninstallCopy, pmUninstallExe);
    unlinkSync(outsideUninstallCopy);
    console.log("ok uninstaller-copy-refused (outside Program Files)");

    // Both installs present: install per-user alongside the machine copy,
    // then prove each uninstaller removes only its own install and
    // registration while the other survives.
    removeTree(installDir);
    runAsPerUser(installer, ["/S", "/NS", "/CurrentUser", `/D=${installDir}`], "coexist: per-user install");
    need(existsSync(join(installDir, "cleancodeshit-desktop.exe")), "coexist: per-user install missing");
    need(existsSync(pmExe), "coexist: machine install missing after per-user install");
    need(perUserKeyPresent(), "coexist: per-user registration missing");
    need(regExists(HKLM_REG_KEY), "coexist: machine registration missing");

    // An elevated per-user uninstaller pointed at the machine directory
    // with _?= is not the installed machine uninstaller (image binding by
    // canonical final path), so it must refuse and touch nothing.
    const elevatedScript = `$p = Start-Process -FilePath ${quotePs(join(installDir, "uninstall.exe"))} -ArgumentList ${quotePs(`/S _?=${perMachineDir}`)} -Wait -PassThru; exit $p.ExitCode`;
    const elevatedUnbound = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", elevatedScript], {
      encoding: "utf8",
      windowsHide: true,
    });
    need(
      elevatedUnbound.status === REFUSED,
      `coexist: elevated per-user uninstaller pointed at machine dir did not refuse (${elevatedUnbound.status})`,
    );
    need(
      existsSync(pmExe) && existsSync(join(installDir, "cleancodeshit-desktop.exe")),
      "coexist: unbound elevated per-user uninstaller touched an install",
    );
    console.log("ok elevated-peruser-unbound-refused (machine dir pointer)");

    // Nested registered path: an untrusted intermediate ancestor must stop
    // the elevation gate before anything is relaunched or removed.
    const nestedDir = join(perMachineDir, "sub", "deep");
    mkdirSync(nestedDir, { recursive: true });
    copyFileSync(pmUninstallExe, join(nestedDir, "uninstall.exe"));
    run("icacls.exe", [join(perMachineDir, "sub"), "/grant", "*S-1-5-32-545:(M)"], "nested: grant Users modify on intermediate ancestor");
    run("reg.exe", ["add", HKLM_REG_KEY, "/ve", "/t", "REG_SZ", "/d", nestedDir, "/f"], "nested: register deep install dir");
    const nestedScript = perUserLaunchScript(join(nestedDir, "uninstall.exe"), ["/P", `_?=${nestedDir}`]);
    const nestedResult = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", nestedScript], {
      encoding: "utf8",
      timeout: 180000,
      windowsHide: true,
    });
    need(
      nestedResult.status === REFUSED,
      `nested: uninstaller under an untrusted ancestor was not refused as such (${nestedResult.status})`,
    );
    need(existsSync(pmExe) && existsSync(join(nestedDir, "uninstall.exe")), "nested: refused run removed installed files");
    run("reg.exe", ["add", HKLM_REG_KEY, "/ve", "/t", "REG_SZ", "/d", perMachineDir, "/f"], "nested: restore machine install dir registration");
    removeTree(join(perMachineDir, "sub"));
    console.log("ok nested-ancestor-refused (untrusted intermediate)");

    // An elevated run must not act on a per-user install either.
    const elevatedOwnScript = `$p = Start-Process -FilePath ${quotePs(join(installDir, "uninstall.exe"))} -ArgumentList ${quotePs(`/S _?=${installDir}`)} -Wait -PassThru; exit $p.ExitCode`;
    const elevatedOwn = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", elevatedOwnScript], {
      encoding: "utf8",
      windowsHide: true,
    });
    need(
      elevatedOwn.status === REFUSED && existsSync(join(installDir, "cleancodeshit-desktop.exe")),
      `coexist: elevated run of the per-user uninstaller did not refuse (${elevatedOwn.status})`,
    );
    console.log("ok elevated-peruser-uninstall-refused (own directory)");

    // The account that uninstalls the machine copy can have a per-user
    // registration of its own, and any of its programs can write one. It must
    // not turn the machine uninstall into a per-user one.
    const accountUninstallKey = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit";
    run("reg.exe", ["add", accountUninstallKey, "/v", "CurrentUser", "/t", "REG_SZ", "/d", "1", "/f"], "scope: seed per-user registration");
    const pmOutside = seed("per-machine");
    const pmLinks = ["symlink-dir", "symlink-file"].filter((entry) => probe(join(owned, entry))?.isSymbolicLink());
    runUninstallerUnquoted(
      pmUninstallExe,
      `/S /DELETEAPPDATA /AllUsers _?=${perMachineDir}`,
      "per-machine: uninstall",
    );
    need(!existsSync(pmExe) && !existsSync(pmElevateExe), "per-machine: uninstaller left binaries behind");
    need(!regExists(HKLM_REG_KEY), `per-machine: expected ${HKLM_REG_KEY} to be removed`);
    need(!regExists(registeredMachineKey), "scope: machine uninstall left its own registration behind");
    need(regExists(accountUninstallKey), "scope: machine uninstall removed the per-user registration of the same account");
    spawnSync("reg.exe", ["delete", accountUninstallKey, "/f"], { windowsHide: true });
    console.log("ok machine-scope-ignores-user-registration (HKCU CurrentUser)");
    // The running uninstaller stays until the next restart, so an install
    // before that restart must stop instead of losing its new uninstaller.
    need(regExists(restartKey), "restart: machine uninstall did not mark its pending delete");
    const pendingDeletes = spawnSync(
      "reg.exe",
      ["query", "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager", "/v", "PendingFileRenameOperations"],
      { encoding: "utf8", windowsHide: true },
    ).stdout ?? "";
    need(
      pendingDeletes.toLowerCase().includes("clean code shit\\uninstall.exe"),
      "restart: machine uninstall did not schedule the delete of uninstall.exe",
    );
    const { result: beforeRestart } = execInstaller(installer, ["/S", "/NS", "/AllUsers"], "restart: install before the restart");
    need(
      beforeRestart.status === REFUSED && !existsSync(pmExe) && !regExists(registeredMachineKey),
      `restart: an install before the restart was not refused as such (${beforeRestart.status})`,
    );
    spawnSync("reg.exe", ["delete", restartKey, "/f"], { windowsHide: true });
    console.log("ok install-waits-for-restart (/REBOOTOK)");
    need(
      existsSync(join(installDir, "cleancodeshit-desktop.exe")),
      "coexist: machine uninstall removed the per-user install",
    );
    need(perUserKeyPresent(), "coexist: machine uninstall removed the per-user registration");
    need(readFileSync(join(owned, "EBWebView", "Default", "Cache", "data.bin"), "utf8") === "cache", "per-machine: cache was changed or removed");
    need(readFileSync(join(owned, "top.txt"), "utf8") === "top", "per-machine: top.txt was changed or removed");
    need(probe(join(owned, "EBWebView", "junction-out"))?.isSymbolicLink(), "per-machine: junction-out was removed");
    for (const entry of pmLinks) {
      need(probe(join(owned, entry))?.isSymbolicLink(), `per-machine: ${entry} was removed`);
    }
    outsideIntact(pmOutside);
    untouchedNeighbours();
    runAsPerUser(join(installDir, "uninstall.exe"), ["/S", "/DELETEAPPDATA", "/CurrentUser", `_?=${installDir}`], "coexist: per-user uninstall");
    need(
      !existsSync(join(installDir, "cleancodeshit-desktop.exe")),
      "coexist: per-user uninstaller did not run to its end",
    );
    need(!regExistsPerUser(), "coexist: per-user uninstall left its registration behind");
    // The registered quiet command of a per-user install runs without _?=, so
    // its own copy in TEMP can remove the executable and the folder.
    runAsPerUser(installer, ["/S", "/NS", "/CurrentUser", `/D=${installDir}`], "quiet: per-user install");
    const perUserQuiet = withPerUserHiveLoaded(() =>
      spawnSync(
        "reg.exe",
        ["query", `HKU\\${perUserSid}\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit`, "/v", "QuietUninstallString"],
        { encoding: "utf8", windowsHide: true },
      ).stdout ?? "",
    ) ?? "";
    need(
      perUserQuiet.includes('uninstall.exe" /S') && !perUserQuiet.includes("_?="),
      `quiet: unexpected per-user quiet uninstall command: ${perUserQuiet}`,
    );
    // Without /D= the installer returns to the custom folder it stored: on a
    // passive reinstall, where the reinstall page runs the previous uninstaller
    // from that folder first, and after an uninstall that kept the setting.
    const customExe = join(installDir, "cleancodeshit-desktop.exe");
    const defaultDirs = [["Clean Code Shit"], ["Programs", "Clean Code Shit"]].map((parts) =>
      join(perUserProfile, "AppData", "Local", ...parts));
    const backInCustomFolder = (label) => {
      need(existsSync(customExe) && existsSync(join(installDir, "uninstall.exe")), `${label}: did not return to ${installDir}`);
      need(!defaultDirs.some((path) => probe(path)), `${label}: installed into the default folder`);
    };
    // Only an uninstall deletes the registration key, so a stray value in it
    // that is gone afterwards proves the previous uninstaller really ran.
    const perUserUninstallKey = `HKU\\${perUserSid}\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit`;
    // Windows may still be unloading the profile hive after the last run, so
    // the add is retried like the reads.
    let strayAdded = false;
    for (let attempt = 0; attempt < 60 && !strayAdded; attempt++) {
      if (attempt > 0) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
      strayAdded = withPerUserHiveLoaded(() =>
        spawnSync("reg.exe", ["add", perUserUninstallKey, "/v", "CcsFixtureStray", "/t", "REG_SZ", "/d", "1", "/f"], { encoding: "utf8", windowsHide: true }).status === 0,
      ) === true;
    }
    need(strayAdded, "custom folder: could not seed the stray registration value");
    runAsPerUser(installer, ["/P", "/NS", "/CurrentUser"], "custom folder: passive reinstall");
    backInCustomFolder("custom folder: passive reinstall");
    let registration = "";
    for (let attempt = 0; attempt < 60 && !registration.includes("QuietUninstallString"); attempt++) {
      if (attempt > 0) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
      registration = withPerUserHiveLoaded(() =>
        spawnSync("reg.exe", ["query", perUserUninstallKey], { encoding: "utf8", windowsHide: true }).stdout ?? "",
      ) ?? "";
    }
    need(
      registration.includes("QuietUninstallString") && !registration.includes("CcsFixtureStray"),
      `custom folder: the passive reinstall did not run the previous uninstaller: ${registration}`,
    );
    runAsPerUser(join(installDir, "uninstall.exe"), ["/S", "/CurrentUser", `_?=${installDir}`], "custom folder: silent uninstall");
    need(!existsSync(customExe), "custom folder: uninstaller did not run to its end");
    runAsPerUser(installer, ["/S", "/NS", "/CurrentUser"], "custom folder: install after uninstall");
    backInCustomFolder("custom folder: install after uninstall");
    console.log("ok reinstall-returns-to-custom-folder (/P and /S without /D=)");
    runAsPerUser(join(installDir, "uninstall.exe"), ["/S"], "quiet: per-user uninstall");
    for (let attempt = 0; attempt < 120 && existsSync(installDir); attempt++) {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
    }
    need(!existsSync(installDir), "quiet: per-user uninstall left its own files behind");
    console.log("ok quiet-peruser-uninstall-removes-itself (registered command)");
    removeTree(installDir);
    console.log("ok coexist-uninstalls (/CurrentUser + /AllUsers)");
    for (const path of [owned, ...created]) removeTree(path);
    created.length = 0;
    removeTree(perMachineDir);
    console.log("ok per-machine-allusers (/ALLUSERS)");
    console.log(`Uninstall safety fixture ok${skipped.length ? `; skipped ${[...new Set(skipped)].join(", ")}` : ""}`);
  } finally {
    spawnSync("reg.exe", ["delete", REG_KEY, "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", "HKLM\\Software\\cleancodeshit-restart-pending", "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", HKLM_REG_KEY, "/f"], { windowsHide: true });
    spawnSync("reg.exe", ["delete", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Clean Code Shit", "/f"], { windowsHide: true });
    if (perUserSid) {
      const cleanupScript = `try { $p = Get-CimInstance Win32_UserProfile -Filter "SID='${perUserSid}'"; if ($p) { Remove-CimInstance -InputObject $p } } catch {}; try { Remove-LocalUser -SID '${perUserSid}' } catch {}`;
      const cleanup = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", cleanupScript], { encoding: "utf8", windowsHide: true });
      if (cleanup.status !== 0) console.log(`per-user cleanup failed: ${cleanup.stderr ?? ""}`);
      if (perUserProfile) {
        try { removeTree(perUserProfile); } catch (error) { console.log(`cleanup of ${perUserProfile} failed: ${error.message}`); }
      }
    }
    for (const path of [owned, sibling, ownedRoaming, ...created, installDir, perMachineDir, base]) {
      try { removeTree(path); } catch (error) { console.log(`cleanup of ${path} failed: ${error.message}`); }
    }
  }
}

const [mode, ...args] = process.argv.slice(2);
if (mode === "static" && args.length === 0) verifyStatic();
else if (mode === "fixture" && args.length === 1) verifyFixture(resolve(args[0]));
else throw new Error("Use: static | fixture <installer.exe>");
