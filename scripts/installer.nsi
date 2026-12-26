Unicode true
!include "FileFunc.nsh"
Name "SyncWave"
OutFile "..\dist\SyncWave_${VERSION}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\SyncWave"
RequestExecutionLevel user
SetCompressor /SOLID lzma
Icon "..\src-tauri\icons\icon.ico"
UninstallIcon "..\src-tauri\icons\icon.ico"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\SyncWave"
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

LoadLanguageFile "${NSISDIR}\Contrib\Language files\English.nlf"
LoadLanguageFile "${NSISDIR}\Contrib\Language files\SimpChinese.nlf"
LangString CloseSyncWave ${LANG_ENGLISH} "SyncWave is still in use. Quit SyncWave from the system tray and retry."
LangString CloseSyncWave ${LANG_SIMPCHINESE} "SyncWave 仍被占用。请从系统托盘退出 SyncWave 后重试。"

Function WaitForSyncWave
  ; SYNCHRONIZE only. The updater may already have exited by this point.
  waitForExit:
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} "$0" "/UPDATEPID=" $1
    IfErrors checkFile
    System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i r1) p.r2'
    StrCmp $2 0 checkFile
    System::Call 'kernel32::WaitForSingleObject(p r2, i 15000) i.r3'
    System::Call 'kernel32::CloseHandle(p r2)'
    StrCmp $3 0 checkFile busy

  ; Older clients don't pass a PID. Probe without truncating the existing
  ; executable, including when another process still holds the file open.
  checkFile:
    StrCpy $4 150
  probe:
    IfFileExists "$INSTDIR\syncwave.exe" 0 ready
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\syncwave.exe", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r2'
    StrCmp $2 -1 locked
    System::Call 'kernel32::CloseHandle(p r2)'
    Goto ready
  locked:
    Sleep 100
    IntOp $4 $4 - 1
    StrCmp $4 0 busy probe
  busy:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(CloseSyncWave)" /SD IDCANCEL IDRETRY waitForExit
    SetErrorLevel 2
    Abort
  ready:
    ClearErrors
FunctionEnd

Section "SyncWave"
  Call WaitForSyncWave
  SetOutPath "$INSTDIR"
  File /oname=syncwave.exe "..\dist\SyncWave_portable.exe"
  File /oname=LICENSE.txt "..\LICENSE"
  File "..\THIRD-PARTY-NOTICES.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\SyncWave.lnk" "$INSTDIR\syncwave.exe" "--history"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "SyncWave"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\syncwave.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  IfSilent +2
  Exec '"$INSTDIR\syncwave.exe" --settings'
SectionEnd

Section "Uninstall"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "SyncWave"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$SMPROGRAMS\SyncWave.lnk"
  Delete "$INSTDIR\syncwave.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
