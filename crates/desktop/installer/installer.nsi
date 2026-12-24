!addplugindir /usr/share/nsis/Plugins

!include LogicLib.nsh
!include "MUI2.nsh" # ModernUI
!include "Win\COM.nsh"

!define APP_NAME "Alembic"
!define COMP_NAME "Alembic contributors"
!define VERSION "0.1.0.0"
!define COPYRIGHT "Alembic contributors"
!define DESCRIPTION "Installer for Alembic, an Asheron's Call launcher"
!define INSTALLER_NAME "alembic-installer.exe"
# Not alembic.exe: that's the CLI's name, and it must be able to share $INSTDIR
!define MAIN_APP_EXE "alembic-desktop.exe"
# What the desktop app was installed as before the CLI took the name
!define OLD_APP_EXE "alembic.exe"
!define ICON "../assets/alembic.ico"
!define BANNER "banner.bmp"

# The desktop app is 64-bit. cork and the DLL have to be 32-bit, like the game
# client they're injected into.
!define NATIVE_BUILD_DIR "..\..\..\target\release"
!define WIN32_BUILD_DIR "..\..\..\target\i686-pc-windows-msvc\release"

!define INSTALL_DIR "$PROGRAMFILES64\${APP_NAME}"
!define INSTALL_TYPE "SetShellVarContext all"
!define REG_ROOT "HKLM"
!define REG_APP_PATHS "Software\Microsoft\Windows\CurrentVersion\App Paths"
!define REG_APP_PATH "${REG_APP_PATHS}\${MAIN_APP_EXE}"
!define REG_OLD_APP_PATH "${REG_APP_PATHS}\${OLD_APP_EXE}"
!define UNINSTALL_PATH "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
!define REG_START_MENU "Alembic"

var SM_Folder
var OldApp # Path of the old desktop app, if this install removed it

VIProductVersion  "${VERSION}"
VIAddVersionKey "ProductName"  "${APP_NAME}"
VIAddVersionKey "CompanyName"  "${COMP_NAME}"
VIAddVersionKey "LegalCopyright"  "${COPYRIGHT}"
VIAddVersionKey "FileDescription"  "${DESCRIPTION}"
VIAddVersionKey "FileVersion"  "${VERSION}"

SetCompressor /SOLID Lzma
Unicode true
Name "${APP_NAME}"
Caption "${APP_NAME}"
OutFile "${INSTALLER_NAME}"
BrandingText "${APP_NAME}"
# Find an existing install by its uninstaller, whose name is the same in every
# version. NSIS strips the file name.
InstallDirRegKey "${REG_ROOT}" "${UNINSTALL_PATH}" "UninstallString"
InstallDir "${INSTALL_DIR}"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_WELCOMEPAGE_TEXT "Setup will guide you through the installation of ${APP_NAME}.$\r$\n\
$\r$\n\
Click Next to continue."
!define MUI_WELCOMEFINISHPAGE_BITMAP "${BANNER}"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "${BANNER}"
!define MUI_ABORTWARNING
!define MUI_UNABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${MAIN_APP_EXE}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY

!ifdef REG_START_MENU
    !define MUI_STARTMENUPAGE_DEFAULTFOLDER "${APP_NAME}"
    !define MUI_STARTMENUPAGE_REGISTRY_ROOT "${REG_ROOT}"
    !define MUI_STARTMENUPAGE_REGISTRY_KEY "${UNINSTALL_PATH}"
    !define MUI_STARTMENUPAGE_REGISTRY_VALUENAME "${REG_START_MENU}"
    !insertmacro MUI_PAGE_STARTMENU Application $SM_Folder
!endif

!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "English"

Function UninstallMSI
    # $R0 should contain the GUID of the application
    StrCmp $R0 "" UninstallMSI_nomsi
    MessageBox MB_YESNOCANCEL|MB_ICONQUESTION  "A previous version of Alembic was found. It is recommended that you uninstall it first.$\n$\nDo you wish to do that now?" IDNO UninstallMSI_nomsi IDYES UninstallMSI_yesmsi
    Abort
    UninstallMSI_yesmsi:
        MessageBox MB_OK $R0
        ExecWait '"msiexec.exe" /x $R0'
    UninstallMSI_nomsi:
        DetailPrint "User declined MSI uninstallation"
FunctionEnd

# Remove a desktop app installed as alembic.exe, so that it isn't mistaken for
# the CLI. Only that app registered an App Paths key for alembic.exe, so without
# the key any alembic.exe is the CLI and is left alone.
Function RemoveOldApp
    ReadRegStr $R0 ${REG_ROOT} "${REG_OLD_APP_PATH}" ""
    ${If} $R0 == ""
        Return
    ${EndIf}

    ${Do}
        ClearErrors
        Delete "$R0"
        ${IfNot} ${Errors}
            ${ExitDo}
        ${EndIf}
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Could not remove the old version of ${APP_NAME}:$\n$R0$\n$\nClose ${APP_NAME} and try again." /SD IDCANCEL IDRETRY +2
        Abort "Could not remove $R0"
    ${Loop}
    StrCpy $OldApp $R0

    # Upgrading with an older installer left the app under its build name too
    Delete "$INSTDIR\desktop.exe"

    # This install may use another Start Menu folder or create no shortcuts, which
    # would leave the old ones pointing to the removed file
    Delete "$DESKTOP\${APP_NAME}.lnk"
    !ifdef REG_START_MENU
        ReadRegStr $R1 ${REG_ROOT} "${UNINSTALL_PATH}" "${REG_START_MENU}"
        ${If} $R1 != ""
            Delete "$SMPROGRAMS\$R1\${APP_NAME}.lnk"
            Delete "$SMPROGRAMS\$R1\Uninstall ${APP_NAME}.lnk"
            RmDir "$SMPROGRAMS\$R1"
        ${EndIf}
    !endif
FunctionEnd

# Point taskbar pins for the removed app to the new one. Pins are the user's own
# copies of a shortcut, so replacing our shortcuts doesn't update them. This only
# reaches the pins of the user running the installer.
Function UpdatePins
    ${If} $OldApp == ""
        Return
    ${EndIf}

    # This installer is 32-bit, and Windows may tell it that a shortcut into
    # "Program Files" goes to "Program Files (x86)", so accept that path as well
    StrCpy $R5 $OldApp
    StrLen $R6 "$PROGRAMFILES64\"
    StrCpy $R7 $OldApp $R6
    ${If} $R7 == "$PROGRAMFILES64\"
        StrCpy $R7 $OldApp "" $R6
        StrCpy $R5 "$PROGRAMFILES32\$R7"
    ${EndIf}

    SetShellVarContext current
    StrCpy $R1 "$QUICKLAUNCH\User Pinned\TaskBar"
    ${INSTALL_TYPE}

    FindFirst $R2 $R3 "$R1\*.lnk"
    ${DoWhile} $R3 != ""
        !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
        ${If} $0 P<> 0
            ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
            ${If} $1 P<> 0
                ${IPersistFile::Load} $1 '("$R1\$R3",${STGM_READWRITE}).r2'
                ${If} $2 = 0
                    ${IShellLink::GetPath} $0 '(.r3,${NSIS_MAX_STRLEN},0,0)'
                    ${If} $3 == $OldApp
                    ${OrIf} $3 == $R5
                        ${IShellLink::SetPath} $0 '("$INSTDIR\${MAIN_APP_EXE}")'
                        ${IShellLink::SetWorkingDirectory} $0 '("$INSTDIR")'
                        ${IShellLink::SetIconLocation} $0 '("$INSTDIR\${MAIN_APP_EXE}",0)'
                        ${IPersistFile::Save} $1 '("$R1\$R3",1)'
                        # SHCNE_UPDATEITEM, SHCNF_PATHW
                        System::Call 'SHELL32::SHChangeNotify(i0x2000,i5,w"$R1\$R3",p0)'
                    ${EndIf}
                ${EndIf}
                ${IUnknown::Release} $1 ""
            ${EndIf}
            ${IUnknown::Release} $0 ""
        ${EndIf}
        FindNext $R2 $R3
    ${Loop}
    FindClose $R2
FunctionEnd

Section -MainProgram
    ${INSTALL_TYPE}

    # Search for an old version installed via the previous WiX installer and remove it found
    !define upgradecode {A1365246-AB09-43F9-ACB5-07EE4DAE9EC3} ;Alembic WiX installer UpgradeCode
    System::Call 'MSI::MsiEnumRelatedProducts(t "${upgradecode}",i0,i r0,t.r1)i.r2'
    ${If} $2 = 0
        push $R0
        StrCpy $R0 $1
        Call UninstallMSI
        pop $R0
    ${EndIf}

    Call RemoveOldApp

    SetOverwrite ifnewer
    SetOutPath "$INSTDIR"

    File "/oname=${MAIN_APP_EXE}" "${NATIVE_BUILD_DIR}\desktop.exe"
    # The app looks for cork.exe next to itself
    File "${WIN32_BUILD_DIR}\cork.exe"
    File "${WIN32_BUILD_DIR}\alembic.dll"
    File "..\assets\logo.png"
    Rename "$INSTDIR\alembic.dll" "$INSTDIR\Alembic.dll"

    Call UpdatePins
    # Not sooner: if this install is aborted, the next one still has to find the
    # old app's path to update the pins
    ${If} $OldApp != ""
        DeleteRegKey ${REG_ROOT} "${REG_OLD_APP_PATH}"
    ${EndIf}
SectionEnd

Section -Icons_Reg
    SetOutPath "$INSTDIR"
    WriteUninstaller "$INSTDIR\uninstall.exe"

    !ifdef REG_START_MENU
        !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
        CreateDirectory "$SMPROGRAMS\$SM_Folder"
        CreateShortCut "$SMPROGRAMS\$SM_Folder\${APP_NAME}.lnk" "$INSTDIR\${MAIN_APP_EXE}"
        CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${MAIN_APP_EXE}"
        CreateShortCut "$SMPROGRAMS\$SM_Folder\Uninstall ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"

        !insertmacro MUI_STARTMENU_WRITE_END
    !endif

    !ifndef REG_START_MENU
        CreateDirectory "$SMPROGRAMS\${APP_NAME}"
        CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${MAIN_APP_EXE}"
        CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${MAIN_APP_EXE}"
        CreateShortCut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
    !endif

    WriteRegStr ${REG_ROOT} "${REG_APP_PATH}" "" "$INSTDIR\${MAIN_APP_EXE}"
    WriteRegStr ${REG_ROOT} "${UNINSTALL_PATH}"  "DisplayName" "${APP_NAME}"
    WriteRegStr ${REG_ROOT} "${UNINSTALL_PATH}"  "UninstallString" "$INSTDIR\uninstall.exe"
    WriteRegStr ${REG_ROOT} "${UNINSTALL_PATH}"  "DisplayIcon" "$INSTDIR\${MAIN_APP_EXE}"
    WriteRegStr ${REG_ROOT} "${UNINSTALL_PATH}"  "DisplayVersion" "${VERSION}"
    WriteRegStr ${REG_ROOT} "${UNINSTALL_PATH}"  "Publisher" "${COMP_NAME}"
SectionEnd

Section Uninstall
    ${INSTALL_TYPE}

    RmDir /r "$INSTDIR"

    !ifdef REG_START_MENU
        !insertmacro MUI_STARTMENU_GETFOLDER "Application" $SM_Folder
        Delete "$SMPROGRAMS\$SM_Folder\${APP_NAME}.lnk"
        Delete "$SMPROGRAMS\$SM_Folder\Uninstall ${APP_NAME}.lnk"
        Delete "$DESKTOP\${APP_NAME}.lnk"

        RmDir "$SMPROGRAMS\$SM_Folder"
    !endif

    !ifndef REG_START_MENU
        Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
        Delete "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk"

        Delete "$DESKTOP\${APP_NAME}.lnk"
        RmDir "$SMPROGRAMS\${APP_NAME}"
    !endif

    DeleteRegKey ${REG_ROOT} "${REG_APP_PATH}"
    DeleteRegKey ${REG_ROOT} "${UNINSTALL_PATH}"
SectionEnd
