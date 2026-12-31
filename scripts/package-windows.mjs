import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const projectRoot = resolve(import.meta.dirname, '..')
const nshConfigPath = join(projectRoot, 'nsh.json')

export const EXECUTABLE_BASENAME = 'lore-client'
export const EXECUTABLE_FILENAME = `${EXECUTABLE_BASENAME}.exe`
export const INSTALLER_BASENAME = `${EXECUTABLE_BASENAME}-setup`
export const DEFAULT_APP_ID = 'com.aminyabut.loreclientboards'

function escapePascalString(value) {
  return String(value).replaceAll("'", "''")
}

function buildLegacyUpgradePascalBlock(displayName, appId) {
  const escName = escapePascalString(displayName)
  const escExe = escapePascalString(EXECUTABLE_FILENAME)
  const escAltExe = escapePascalString(`${displayName}.exe`)
  const escAppId = escapePascalString(appId)
  return `
function LoreRmStart(var Session: DWORD; Flags: DWORD; Key: String): DWORD;
  external 'RmStartSession@rstrtmgr.dll stdcall setuponly';
function LoreRmRegister(Session: DWORD; Files: UINT; var Names: String; Apps: UINT; App: DWORD; Services: UINT; Service: DWORD): DWORD;
  external 'RmRegisterResources@rstrtmgr.dll stdcall setuponly';
function LoreRmShutdown(Session: DWORD; Flags: DWORD; Status: DWORD): DWORD;
  external 'RmShutdown@rstrtmgr.dll stdcall setuponly';
function LoreRmEnd(Session: DWORD): DWORD;
  external 'RmEndSession@rstrtmgr.dll stdcall setuponly';

var
  LoreHadLegacyDesktopShortcut: Boolean;

function LoreTrimBackslash(Value: String): String;
begin
  Result := RemoveQuotes(Trim(Value));
  while (Length(Result) > 3) and (Copy(Result, Length(Result), 1) = '\\') do
    Delete(Result, Length(Result), 1);
end;

function LoreIsLegacyNsisUninstaller(UninstallCmd: String): Boolean;
var
  Exe: String;
begin
  Exe := NshProgram(UninstallCmd);
  Result := (Exe <> '') and (CompareText(ExtractFileName(Exe), 'uninstall.exe') = 0);
end;

function LoreHasPrefix(const Value, Prefix: String): Boolean;
begin
  Result := (Length(Prefix) > 0) and (CompareText(Copy(Value, 1, Length(Prefix)), Prefix) = 0);
end;

function LoreIsProtectedDataDir(Dir: String): Boolean;
var
  Clean, Norm: String;
begin
  Clean := LoreTrimBackslash(Dir);
  if Length(Clean) <= 3 then
  begin
    Result := True;
    Exit;
  end;
  Norm := AddBackslash(Clean);
  Result :=
    LoreHasPrefix(Norm, AddBackslash(ExpandConstant('{userappdata}')))
    or LoreHasPrefix(Norm, AddBackslash(ExpandConstant('{localappdata}\\com.lore.client')))
    or LoreHasPrefix(Norm, AddBackslash(ExpandConstant('{localappdata}\\${escAppId}')))
    or LoreHasPrefix(Norm, AddBackslash(ExpandConstant('{localappdata}\\com.arnochenfx.loreclient')))
    or (CompareText(Norm, AddBackslash(ExpandConstant('{localappdata}'))) = 0)
    or (CompareText(Norm, AddBackslash(ExpandConstant('{autopf}'))) = 0)
    or (CompareText(Norm, AddBackslash(ExpandConstant('{win}'))) = 0)
    or (CompareText(Norm, AddBackslash(ExpandConstant('{sys}'))) = 0);
end;

function LoreDetectLegacyNsisDir(var LegacyDir: String; var HasHkcuKey: Boolean): Boolean;
var
  UninstallStr, InstallLoc, FallbackDir, SubKey: String;
begin
  Result := False;
  LegacyDir := '';
  HasHkcuKey := False;
  SubKey := 'Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${escName}';

  if RegQueryStringValue(HKEY_CURRENT_USER, SubKey, 'UninstallString', UninstallStr)
    and LoreIsLegacyNsisUninstaller(UninstallStr) then
  begin
    HasHkcuKey := True;
    if RegQueryStringValue(HKEY_CURRENT_USER, SubKey, 'InstallLocation', InstallLoc) then
      InstallLoc := LoreTrimBackslash(InstallLoc)
    else
      InstallLoc := '';
    if (InstallLoc <> '') and (not LoreIsProtectedDataDir(InstallLoc)) then
      LegacyDir := InstallLoc
    else
      LegacyDir := LoreTrimBackslash(ExtractFileDir(NshProgram(UninstallStr)));
    Result := True;
    Exit;
  end;

  if RegQueryStringValue(HKEY_LOCAL_MACHINE, SubKey, 'UninstallString', UninstallStr)
    and LoreIsLegacyNsisUninstaller(UninstallStr) then
  begin
    if RegQueryStringValue(HKEY_LOCAL_MACHINE, SubKey, 'InstallLocation', InstallLoc) then
      InstallLoc := LoreTrimBackslash(InstallLoc)
    else
      InstallLoc := '';
    if (InstallLoc <> '') and (not LoreIsProtectedDataDir(InstallLoc)) then
      LegacyDir := InstallLoc
    else
      LegacyDir := LoreTrimBackslash(ExtractFileDir(NshProgram(UninstallStr)));
    Result := True;
    Exit;
  end;

  FallbackDir := LoreTrimBackslash(ExpandConstant('{localappdata}\\${escName}'));
  if FileExists(FallbackDir + '\\uninstall.exe')
    and (not FileExists(FallbackDir + '\\unins000.exe'))
    and (not DirExists(FallbackDir + '\\nsh')) then
  begin
    LegacyDir := FallbackDir;
    Result := True;
  end;
end;

function LoreResolveDefaultDir(Param: String): String;
var
  LegacyDir: String;
  HasHkcu: Boolean;
begin
  if LoreDetectLegacyNsisDir(LegacyDir, HasHkcu)
    and (LegacyDir <> '')
    and (not LoreIsProtectedDataDir(LegacyDir)) then
    Result := LegacyDir
  else
    Result := ExpandConstant('{autopf}\\${escName}');
end;

procedure LoreCloseExecutable(const ExePath: String);
var
  Session: DWORD;
  Key, Target: String;
  Attempt: Integer;
begin
  if (not FileExists(ExePath)) or (not NshRuns(ExePath)) then
    Exit;
  SetLength(Key, 33);
  Target := ExePath;
  if LoreRmStart(Session, 0, Key) = 0 then
  begin
    if LoreRmRegister(Session, 1, Target, 0, 0, 0, 0) = 0 then
    begin
      LoreRmShutdown(Session, 0, 0);
      Sleep(250);
      if NshRuns(ExePath) then
        LoreRmShutdown(Session, 1, 0);
    end;
    LoreRmEnd(Session);
  end;
  for Attempt := 1 to 10 do
  begin
    if not NshRuns(ExePath) then
      Exit;
    Sleep(200);
  end;
end;

procedure LoreRetireLegacyBundleDir(const DirPath, TargetAppDir: String);
begin
  if (DirPath = '') or LoreIsProtectedDataDir(DirPath) or (not DirExists(DirPath)) then
    Exit;
  LoreCloseExecutable(DirPath + '\\${escExe}');
  LoreCloseExecutable(DirPath + '\\${escAltExe}');
  if FileExists(DirPath + '\\${escExe}') then
    DeleteFile(DirPath + '\\${escExe}');
  if FileExists(DirPath + '\\${escAltExe}') then
    DeleteFile(DirPath + '\\${escAltExe}');
  if FileExists(DirPath + '\\uninstall.exe') then
    DeleteFile(DirPath + '\\uninstall.exe');
  if FileExists(DirPath + '\\WebView2Loader.dll') then
    DeleteFile(DirPath + '\\WebView2Loader.dll');
  if CompareText(AddBackslash(DirPath), AddBackslash(TargetAppDir)) <> 0 then
    RemoveDir(DirPath);
end;

function LoreShouldRefreshExistingDesktopShortcut(): Boolean;
begin
  Result := LoreHadLegacyDesktopShortcut and (not WizardIsTaskSelected('desktopicon'));
end;

function InitializeSetup(): Boolean;
begin
  LoreHadLegacyDesktopShortcut :=
    FileExists(ExpandConstant('{autodesktop}\\${escName}.lnk'))
    or FileExists(ExpandConstant('{userdesktop}\\${escName}.lnk'));
  Result := True;
end;

procedure InitializeWizard();
begin
  if LoreHadLegacyDesktopShortcut then
    WizardSelectTasks('desktopicon');
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  TargetDir, LegacyDir, DefaultLocalLegacy, SubKey, UninstallStr: String;
  HasHkcu: Boolean;
begin
  if CurStep <> ssInstall then
    Exit;
  TargetDir := LoreTrimBackslash(ExpandConstant('{app}'));
  DefaultLocalLegacy := LoreTrimBackslash(ExpandConstant('{localappdata}\\${escName}'));
  LoreCloseExecutable(TargetDir + '\\${escExe}');
  LoreCloseExecutable(TargetDir + '\\${escAltExe}');

  if LoreDetectLegacyNsisDir(LegacyDir, HasHkcu) then
  begin
    LoreRetireLegacyBundleDir(LegacyDir, TargetDir);
    if (CompareText(AddBackslash(DefaultLocalLegacy), AddBackslash(LegacyDir)) <> 0)
      and FileExists(DefaultLocalLegacy + '\\uninstall.exe')
      and (not FileExists(DefaultLocalLegacy + '\\unins000.exe')) then
      LoreRetireLegacyBundleDir(DefaultLocalLegacy, TargetDir);

    SubKey := 'Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${escName}';
    if RegQueryStringValue(HKEY_CURRENT_USER, SubKey, 'UninstallString', UninstallStr)
      and LoreIsLegacyNsisUninstaller(UninstallStr) then
    begin
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, SubKey);
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\\lore\\${escName}');
      RegDeleteKeyIfEmpty(HKEY_CURRENT_USER, 'Software\\lore');
    end;

    DeleteFile(ExpandConstant('{autoprograms}\\${escName}.lnk'));
    DeleteFile(ExpandConstant('{userprograms}\\${escName}.lnk'));
    DeleteFile(ExpandConstant('{autoprograms}\\${escName}\\${escName}.lnk'));
    DeleteFile(ExpandConstant('{userprograms}\\${escName}\\${escName}.lnk'));
    RemoveDir(ExpandConstant('{autoprograms}\\${escName}'));
    RemoveDir(ExpandConstant('{userprograms}\\${escName}'));

    if LoreHadLegacyDesktopShortcut then
    begin
      DeleteFile(ExpandConstant('{autodesktop}\\${escName}.lnk'));
      DeleteFile(ExpandConstant('{userdesktop}\\${escName}.lnk'));
    end;
  end;
end;
`
}

function normalizeIconLine(line, appId) {
  const attr = `AppUserModelID: "${appId}"`
  if (/AppUserModelID:\s*"[^"]*"/i.test(line)) {
    return line.replace(/AppUserModelID:\s*"[^"]*"/i, attr)
  }
  const tasksIndex = line.indexOf('; Tasks:')
  if (tasksIndex >= 0) {
    return `${line.slice(0, tasksIndex)}; ${attr}${line.slice(tasksIndex)}`
  }
  return `${line}; ${attr}`
}

/**
 * Rewrite the Inno Setup script generated by `nsh package --target windows`:
 * - Align executable and setup filenames to `lore-client.exe` / `lore-client-setup.exe`.
 * - Preserve `AppUserModelID` across Start Menu and Desktop shortcuts.
 * - Detect and cleanly retire a legacy Tauri NSIS `uninstall.exe` install in-place without
 *   touching AppData, while leaving future Inno Setup `unins000.exe` upgrades untouched.
 */
export function patchWindowsInstallerScript(issText, displayName, appId = DEFAULT_APP_ID) {
  const originalExe = `${displayName}.exe`
  let next = issText
    .replaceAll(`{app}\\${originalExe}`, `{app}\\${EXECUTABLE_FILENAME}`)
    .replaceAll(`\\${originalExe}'`, `\\${EXECUTABLE_FILENAME}'`)
    .replace(/^OutputBaseFilename=.*$/m, `OutputBaseFilename=${INSTALLER_BASENAME}`)
    .replace(/^DefaultDirName=.*$/m, 'DefaultDirName={code:LoreResolveDefaultDir}')

  const programsPrefix = `Name: "{autoprograms}\\${displayName}"`
  const desktopPrefix = `Name: "{autodesktop}\\${displayName}"`
  const refreshLine = `Name: "{autodesktop}\\${displayName}"; Filename: "{app}\\${EXECUTABLE_FILENAME}"; AppUserModelID: "${appId}"; Check: LoreShouldRefreshExistingDesktopShortcut`
  const lines = next.split(/\r?\n/)
  const rewrittenLines = []
  let sawDesktopIcon = false
  let sawRefreshLine = false

  for (const line of lines) {
    if (line.includes('Check: LoreShouldRefreshExistingDesktopShortcut')) {
      sawRefreshLine = true
      rewrittenLines.push(refreshLine)
      continue
    }
    if (line.startsWith(programsPrefix)) {
      rewrittenLines.push(normalizeIconLine(line, appId))
      continue
    }
    if (line.startsWith(desktopPrefix)) {
      sawDesktopIcon = true
      rewrittenLines.push(normalizeIconLine(line, appId))
      if (!sawRefreshLine && !next.includes('Check: LoreShouldRefreshExistingDesktopShortcut')) {
        rewrittenLines.push(refreshLine)
        sawRefreshLine = true
      }
      continue
    }
    rewrittenLines.push(line)
  }

  const lineEnding = issText.includes('\r\n') ? '\r\n' : '\n'
  next = rewrittenLines.join(lineEnding)

  if (!sawDesktopIcon) {
    throw new Error(`Failed to locate Desktop shortcut definition for "${displayName}" in Inno Setup script.`)
  }
  if (!next.includes(`{app}\\${EXECUTABLE_FILENAME}`)) {
    throw new Error(`Failed to rewrite executable references from "${originalExe}" to "${EXECUTABLE_FILENAME}".`)
  }
  if (!next.includes(`OutputBaseFilename=${INSTALLER_BASENAME}`)) {
    throw new Error('Failed to rewrite OutputBaseFilename in Inno Setup script.')
  }
  if (!next.includes('DefaultDirName={code:LoreResolveDefaultDir}')) {
    throw new Error('Failed to rewrite DefaultDirName in Inno Setup script.')
  }

  const helperMarker = 'procedure CurUninstallStepChanged('
  if (!next.includes('function LoreResolveDefaultDir(')) {
    const helperBlock = buildLegacyUpgradePascalBlock(displayName, appId).replaceAll('\n', lineEnding)
    const anchorIndex = next.indexOf(helperMarker)
    if (anchorIndex >= 0) {
      next = `${next.slice(0, anchorIndex)}${helperBlock}${lineEnding}${next.slice(anchorIndex)}`
    } else if (next.includes('[Code]')) {
      next = `${next}${lineEnding}${helperBlock}`
    } else {
      next = `${next}${lineEnding}[Code]${lineEnding}${helperBlock}`
    }
  }

  return next
}

export function findInnoSetupCompiler() {
  const candidates = [
    process.env.ISCC_PATH,
    'C:\\Program Files (x86)\\Inno Setup 6\\ISCC.exe',
    'C:\\Program Files\\Inno Setup 6\\ISCC.exe',
    process.env.LOCALAPPDATA ? join(process.env.LOCALAPPDATA, 'Programs', 'Inno Setup 6', 'ISCC.exe') : ''
  ].filter(Boolean)

  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate
  }

  const probe = spawnSync('where', ['ISCC.exe'], { encoding: 'utf8' })
  if (probe.status === 0) {
    const first = probe.stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find(Boolean)
    if (first && existsSync(first)) return first
  }
  return null
}

function runChecked(command, args, cwd) {
  const result = spawnSync(command, args, {
    cwd,
    stdio: 'inherit',
    shell: process.platform === 'win32' && !command.includes('\\')
  })
  if (result.status !== 0) {
    throw new Error(`Command failed (${result.status ?? 'unknown'}): ${command} ${args.join(' ')}`)
  }
}

/** 打包包含顶层 `<displayName>/` 目录的标准正斜杠 ZIP，确保 `nsh-updater` 跨工具解包一致。 */
function createUpdateZip(outDir, displayName, zipPath) {
  rmSync(zipPath, { force: true })
  const psScript = `
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$outDir = [System.IO.Path]::GetFullPath($env:LORE_PKG_OUT_DIR)
$appDir = Join-Path $outDir $env:LORE_PKG_DISPLAY_NAME
$zipPath = $env:LORE_PKG_ZIP_PATH
$zip = [System.IO.Compression.ZipFile]::Open($zipPath, [System.IO.Compression.ZipArchiveMode]::Create)
try {
  Get-ChildItem -Path $appDir -Recurse -File | Sort-Object FullName | ForEach-Object {
    $rel = $_.FullName.Substring($outDir.Length).TrimStart('\\', '/').Replace('\\', '/')
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $_.FullName, $rel, [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
  }
} finally {
  $zip.Dispose()
}
`
  const result = spawnSync('pwsh', ['-NoProfile', '-NonInteractive', '-Command', psScript], {
    cwd: projectRoot,
    stdio: 'inherit',
    env: {
      ...process.env,
      LORE_PKG_OUT_DIR: outDir,
      LORE_PKG_DISPLAY_NAME: displayName,
      LORE_PKG_ZIP_PATH: zipPath
    }
  })
  if (result.status !== 0) {
    throw new Error(`Failed to create update archive: ${zipPath}`)
  }
}

function resolveOutDirArg(argv) {
  const outArgIndex = argv.indexOf('-o')
  if (outArgIndex >= 0) {
    const candidate = argv[outArgIndex + 1]
    if (candidate && candidate !== '--require-installer') {
      return resolve(projectRoot, candidate)
    }
  }
  return resolve(projectRoot, 'artifacts/native-windows')
}

function main() {
  const argv = process.argv.slice(2)
  const requireInstaller = argv.includes('--require-installer')
  const outDir = resolveOutDirArg(argv)

  const nshConfig = JSON.parse(readFileSync(nshConfigPath, 'utf8'))
  const displayName = String(nshConfig.name || 'Lore Client')
  const appId = String(nshConfig.id || DEFAULT_APP_ID)
  const version = String(nshConfig.version || '')
  if (!version) throw new Error('Missing version in nsh.json.')

  const appDir = join(outDir, displayName)
  const originalExePath = join(appDir, `${displayName}.exe`)
  const alignedExePath = join(appDir, EXECUTABLE_FILENAME)
  const issPath = join(outDir, `${displayName}.iss`)
  const oldPortableZip = join(outDir, `${displayName}.zip`)
  const oldUpdateZip = join(outDir, `${displayName.replace(/\s+/g, '-')}-${version}-windows-x86_64.zip`)
  const oldSetupExe = join(outDir, `${displayName}-setup.exe`)
  const alignedUpdateZip = join(outDir, `${EXECUTABLE_BASENAME}-${version}-windows-x86_64.zip`)
  const alignedSetupExe = join(outDir, `${INSTALLER_BASENAME}.exe`)

  // 先清理旧的可执行文件与历史安装包，避免新旧 exe 共存导致 nsh-updater 无法唯一定位入口。
  rmSync(alignedExePath, { force: true })
  rmSync(oldPortableZip, { force: true })
  rmSync(oldUpdateZip, { force: true })
  rmSync(oldSetupExe, { force: true })
  rmSync(alignedUpdateZip, { force: true })
  rmSync(alignedSetupExe, { force: true })

  runChecked('nsh', ['package', '--target', 'windows', '-o', outDir], projectRoot)

  if (!existsSync(originalExePath)) {
    throw new Error(`Expected packaged executable at ${originalExePath}`)
  }
  renameSync(originalExePath, alignedExePath)

  // 删除 nsh 默认产出的含旧 exe 名的 zip 与 setup，统一产出对齐后的更新归档和安装程序。
  rmSync(oldPortableZip, { force: true })
  rmSync(oldUpdateZip, { force: true })
  rmSync(oldSetupExe, { force: true })

  createUpdateZip(outDir, displayName, alignedUpdateZip)
  console.log(`Built aligned Windows update archive: ${alignedUpdateZip}`)

  if (!existsSync(issPath)) {
    if (requireInstaller) {
      throw new Error(`Missing generated Inno Setup script at ${issPath}`)
    }
    return
  }

  const patchedIss = patchWindowsInstallerScript(readFileSync(issPath, 'utf8'), displayName, appId)
  writeFileSync(issPath, patchedIss, 'utf8')

  const iscc = findInnoSetupCompiler()
  if (iscc) {
    runChecked(iscc, ['/Q', `/O${outDir}`, issPath], outDir)
    if (!existsSync(alignedSetupExe)) {
      throw new Error(`Expected compiled installer at ${alignedSetupExe}`)
    }
    console.log(`Built aligned Windows installer: ${alignedSetupExe}`)
  } else if (requireInstaller) {
    throw new Error('Inno Setup (ISCC.exe) is required when --require-installer is specified.')
  } else {
    console.warn('Inno Setup (ISCC.exe) not found; skipped compiling Windows setup installer.')
  }
}

if (import.meta.main) {
  main()
}
