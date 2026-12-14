; GlassShell user-scoped NSIS installer (no admin rights, never touches C:\Windows).
; Installs the single GlassShell.exe into %LOCALAPPDATA%\GlassShell with Start Menu shortcuts.

!define APP_NAME "GlassShell"
!ifndef VERSION
  !define VERSION "dev"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "..\dist\stage"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\dist\GlassShell-Setup.exe"
!endif

Name "${APP_NAME} ${VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\GlassShell"
RequestExecutionLevel user
SetCompressor /SOLID lzma

Page directory
Page instfiles
UninstPage confirm
UninstPage instfiles

Section "Install"
  SetOutPath "$INSTDIR"
  File "${STAGE_DIR}\GlassShell.exe"
  File "${STAGE_DIR}\README.md"
  File "${STAGE_DIR}\LICENSE"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\GlassShell.lnk" "$INSTDIR\GlassShell.exe" "" "$INSTDIR\GlassShell.exe" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\GlassShell Settings (Animations).lnk" "$INSTDIR\GlassShell.exe" "--settings=animations" "$INSTDIR\GlassShell.exe" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\Restore Windows.lnk" "$INSTDIR\GlassShell.exe" "--restore" "$INSTDIR\GlassShell.exe" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\Uninstall GlassShell.lnk" "$INSTDIR\Uninstall.exe"

  ; Register user-level Add/Remove Programs entry (HKCU only).
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}" "DisplayName" "${APP_NAME} ${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}" "DisplayIcon" "$INSTDIR\GlassShell.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}" "DisplayVersion" "${VERSION}"
SectionEnd

Section "Uninstall"
  ; Always restore Windows stock taskbar and stop the dock before deleting files.
  ExecWait '"$INSTDIR\GlassShell.exe" --restore'

  Delete "$INSTDIR\GlassShell.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${APP_NAME}\GlassShell.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\GlassShell Settings (Animations).lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Restore Windows.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Uninstall GlassShell.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
SectionEnd
