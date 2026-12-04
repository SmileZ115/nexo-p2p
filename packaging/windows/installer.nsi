Unicode true
Target amd64-unicode
SetCompressor /SOLID lzma
SetCompressorDictSize 32

!include "MUI2.nsh"
!include "x64.nsh"
!include /CHARSET=UTF8 "running.nsh"
!include /CHARSET=UTF8 "firewall.nsh"

!ifndef VERSION
  !error "VERSION is required"
!endif
!ifndef STAGE
  !error "STAGE is required"
!endif
!ifndef OUTPUT
  !error "OUTPUT is required"
!endif
!ifndef ICON
  !error "ICON is required"
!endif

Name "Janjinha"
OutFile "${OUTPUT}"
InstallDir "$PROGRAMFILES64\Janjinha"
InstallDirRegKey HKLM "Software\Janjinha" "InstallLocation"
RequestExecutionLevel admin
BrandingText "Janjinha ${VERSION}"
Icon "${ICON}"
UninstallIcon "${ICON}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1046 "ProductName" "Janjinha"
VIAddVersionKey /LANG=1046 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=1046 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1046 "FileDescription" "Instalador do Janjinha"
VIAddVersionKey /LANG=1046 "CompanyName" "Janjinha"
VIAddVersionKey /LANG=1046 "LegalCopyright" "Licença MIT"

!define MUI_ABORTWARNING
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Janjinha.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Abrir o Janjinha"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "PortugueseBR"

Section "Janjinha" Main
  SetShellVarContext all
  Call CloseRunningJanjinha
  ; A file in use fails the install: skipped, it would keep the old version
  ; while the installer still reports success.
  AllowSkipFiles off
  SetOutPath "$INSTDIR"
  File /r "${STAGE}\*"
  Call AllowJanjinhaThroughFirewall

  WriteUninstaller "$INSTDIR\Desinstalar.exe"
  CreateDirectory "$SMPROGRAMS\Janjinha"
  CreateShortcut "$SMPROGRAMS\Janjinha\Janjinha.lnk" "$INSTDIR\Janjinha.exe" "" "$INSTDIR\Janjinha.exe"
  CreateShortcut "$SMPROGRAMS\Janjinha\Desinstalar.lnk" "$INSTDIR\Desinstalar.exe"
  CreateShortcut "$DESKTOP\Janjinha.lnk" "$INSTDIR\Janjinha.exe" "" "$INSTDIR\Janjinha.exe"

  WriteRegStr HKLM "Software\Janjinha" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "DisplayName" "Janjinha"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "Publisher" "Janjinha"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "DisplayIcon" "$INSTDIR\Janjinha.exe"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "UninstallString" '"$INSTDIR\Desinstalar.exe"'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext all
  Delete "$DESKTOP\Janjinha.lnk"
  RMDir /r "$SMPROGRAMS\Janjinha"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janjinha"
  DeleteRegKey HKLM "Software\Janjinha"
  Call un.RemoveJanjinhaFromFirewall
  RMDir /r "$INSTDIR"
SectionEnd
