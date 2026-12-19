Unicode true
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

Section "SyncWave"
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
