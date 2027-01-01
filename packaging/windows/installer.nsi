; VaultPlay Windows installer (NSIS). Per-user install, no admin
; needed to install; the companion asks for admin only to join a
; room (virtual adapter). Build: makensis -DVERSION=0.1.0 -DARCH=x86_64 installer.nsi
; Expects the portable tree at ..\..\target\dist\VaultPlay-Windows-<version>-<arch>
Unicode True
!include "MUI2.nsh"
!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef ARCH
  !define ARCH "x86_64"
!endif
Name "VaultPlay"
OutFile "..\..\target\dist\VaultPlay-Windows-${VERSION}-${ARCH}-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\VaultPlay"
RequestExecutionLevel user
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
Section "VaultPlay"
  SetOutPath "$INSTDIR"
  File /r "..\..\target\dist\VaultPlay-Windows-${VERSION}-${ARCH}\*.*"
  CreateShortcut "$DESKTOP\VaultPlay.lnk" "$INSTDIR\vaultplay-windows.exe"
  CreateDirectory "$SMPROGRAMS\VaultPlay"
  CreateShortcut "$SMPROGRAMS\VaultPlay\VaultPlay.lnk" "$INSTDIR\vaultplay-windows.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
SectionEnd
Section "Uninstall"
  RMDir /r "$INSTDIR"
  Delete "$DESKTOP\VaultPlay.lnk"
  RMDir /r "$SMPROGRAMS\VaultPlay"
SectionEnd
