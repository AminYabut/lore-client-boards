import { describe, expect, test } from 'bun:test'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { DEFAULT_APP_ID, findInnoSetupCompiler, patchWindowsInstallerScript } from './package-windows.mjs'

function sampleNshIss(options?: { omitAppUserModelId?: boolean }) {
  const aumid = options?.omitAppUserModelId ? '' : `; AppUserModelID: "${DEFAULT_APP_ID}"`
  return [
    '[Setup]',
    'AppId=com.aminyabut.loreclientboards',
    'AppName=Lore Client',
    'AppVersion=0.4.0',
    'DefaultDirName={autopf}\\Lore Client',
    'DefaultGroupName=Lore Client',
    'DisableProgramGroupPage=yes',
    'DisableDirPage=auto',
    'PrivilegesRequired=lowest',
    'OutputBaseFilename=Lore Client-setup',
    'UninstallDisplayIcon={app}\\Lore Client.exe',
    'UninstallDisplayName=Lore Client',
    '[Tasks]',
    'Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked',
    '[Files]',
    'Source: "Lore Client\\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs',
    '[Icons]',
    `Name: "{autoprograms}\\Lore Client"; Filename: "{app}\\Lore Client.exe"${aumid}`,
    `Name: "{autodesktop}\\Lore Client"; Filename: "{app}\\Lore Client.exe"${aumid}; Tasks: desktopicon`,
    '[Run]',
    'Filename: "{app}\\Lore Client.exe"; Description: "{cm:LaunchProgram,Lore Client}"; Flags: nowait postinstall skipifsilent',
    '[Code]',
    'function NshProgram(Command: String): String;',
    'var',
    '  Quote: Integer;',
    'begin',
    "  StringChangeEx(Command, #9, ' ', True);",
    '  Result := TrimLeft(Command);',
    "  if Copy(Result, 1, 1) = '\"' then",
    '  begin',
    '    Delete(Result, 1, 1);',
    "    Quote := Pos('\"', Result);",
    '    if Quote > 0 then',
    '      Result := Copy(Result, 1, Quote - 1);',
    '  end;',
    'end;',
    '',
    'function NshRuns(const Exe: String): Boolean;',
    'begin',
    '  Result := FileExists(Exe);',
    'end;',
    '',
    'procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);',
    'var',
    '  Exe: String;',
    'begin',
    '  if CurUninstallStep <> usUninstall then',
    '    Exit;',
    "  Exe := ExpandConstant('{app}') + '\\Lore Client.exe';",
    'end;'
  ].join('\n')
}

describe('Windows installer script naming alignment', () => {
  test('rewrites executables, defaults to legacy NSIS dir, keeps AppUserModelID, and retires only uninstall.exe', () => {
    const output = patchWindowsInstallerScript(sampleNshIss({ omitAppUserModelId: true }), 'Lore Client')
    expect(output).toContain('AppName=Lore Client')
    expect(output).toContain('DefaultDirName={code:LoreResolveDefaultDir}')
    expect(output).toContain('OutputBaseFilename=lore-client-setup')
    expect(output).toContain('UninstallDisplayIcon={app}\\lore-client.exe')
    expect(output).toContain(
      `Name: "{autoprograms}\\Lore Client"; Filename: "{app}\\lore-client.exe"; AppUserModelID: "${DEFAULT_APP_ID}"`
    )
    expect(output).toContain(
      `Name: "{autodesktop}\\Lore Client"; Filename: "{app}\\lore-client.exe"; AppUserModelID: "${DEFAULT_APP_ID}"; Tasks: desktopicon`
    )
    expect(output).toContain(
      `Name: "{autodesktop}\\Lore Client"; Filename: "{app}\\lore-client.exe"; AppUserModelID: "${DEFAULT_APP_ID}"; Check: LoreShouldRefreshExistingDesktopShortcut`
    )
    expect(output).toContain('Filename: "{app}\\lore-client.exe"; Description: "{cm:LaunchProgram,Lore Client}"')
    expect(output).toContain("Exe := ExpandConstant('{app}') + '\\lore-client.exe';")
    expect(output).toContain("CompareText(ExtractFileName(Exe), 'uninstall.exe') = 0")
    expect(output).toContain("not FileExists(FallbackDir + '\\unins000.exe')")
    expect(output).toContain('LoreIsProtectedDataDir')
    expect(output).toContain("external 'RmStartSession@rstrtmgr.dll stdcall setuponly';")
    expect(output).toContain('RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, SubKey);')
    expect(output).not.toContain('Uninstall\\com.aminyabut.loreclientboards_is1')
    expect(output).not.toContain("Lore Client.exe';")
  })

  test('compiles the patched Inno Setup script cleanly when ISCC.exe is installed', () => {
    const iscc = process.platform === 'win32' ? findInnoSetupCompiler() : null
    if (!iscc) return

    const baseTemp = existsSync('D:\\Temp') ? 'D:\\Temp' : tmpdir()
    const tempDir = mkdtempSync(join(baseTemp, 'lore-iss-test-'))
    try {
      const appDir = join(tempDir, 'Lore Client')
      mkdirSync(appDir, { recursive: true })
      writeFileSync(join(appDir, 'lore-client.exe'), Buffer.from('MZ'))
      const issPath = join(tempDir, 'Lore Client.iss')
      const patched = patchWindowsInstallerScript(sampleNshIss(), 'Lore Client', DEFAULT_APP_ID)
      writeFileSync(issPath, patched, 'utf8')

      const result = spawnSync(iscc, ['/Q', `/O${tempDir}`, issPath], {
        cwd: tempDir,
        encoding: 'utf8'
      })
      if (result.status !== 0) {
        throw new Error(`ISCC failed (${result.status}):\n${result.stdout}\n${result.stderr}`)
      }
      expect(existsSync(join(tempDir, 'lore-client-setup.exe'))).toBe(true)
    } finally {
      rmSync(tempDir, { recursive: true, force: true })
    }
  })
})
