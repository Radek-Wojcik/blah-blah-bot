VIAddVersionKey "CompanyName" "Radoslaw Wojcik"
VIAddVersionKey "InternalName" "Blah-Blah-Bot-setup"
VIAddVersionKey "OriginalFilename" "Blah-Blah-Bot-setup.exe"
VIAddVersionKey "Comments" "Local meeting recorder installer (https://github.com/Radek-Wojcik/blah-blah-bot)"

Function VerifyWritableInstDir
  StrCpy $0 0
  IfFileExists "$INSTDIR\*.*" 0 +2
    StrCpy $0 1

  ${If} $0 = 0
    CreateDirectory "$INSTDIR"
  ${EndIf}

  ClearErrors
  FileOpen $1 "$INSTDIR\.bbb-write-test.tmp" w
  IfErrors not_writable
  FileClose $1
  Delete "$INSTDIR\.bbb-write-test.tmp"
  Goto writable_done

  not_writable:
    ${If} $0 = 0
      RMDir "$INSTDIR"
    ${EndIf}
    MessageBox MB_OK|MB_ICONEXCLAMATION "The selected folder cannot be written to:$\r$\n$INSTDIR$\r$\n$\r$\nPlease choose a folder you have permission to write to, such as $LOCALAPPDATA\Blah Blah Bot, rather than Program Files." /SD IDOK
    Abort

  writable_done:
FunctionEnd

Var /GLOBAL VerifiedInstDir

!macro NSIS_HOOK_PREINSTALL
  Call VerifyWritableInstDir
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Verify $INSTDIR is our own installation directory before uninstall deletes files.
  StrCpy $VerifiedInstDir 0
  ${If} $INSTDIR != ""
    IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 +3
      IfFileExists "$INSTDIR\uninstall.exe" 0 +2
        StrCpy $VerifiedInstDir 1
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Keep the shortcut and registry data when this uninstall is part of an update.
  ${If} $UpdateMode <> 1
    ; Match the shell var context used when creating the desktop shortcut before deleting it.
    !if "${INSTALLMODE}" == "perMachine"
      SetShellVarContext all
    !else if "${INSTALLMODE}" == "currentUser"
      SetShellVarContext current
    !else
      !insertmacro SetContext
    !endif
    Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    DeleteRegValue SHCTX "${MANUPRODUCTKEY}" ""
    DeleteRegKey /ifempty SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${MANUKEY}"
    ; Remove runtime leftovers (such as Python __pycache__) inside the worker folder (the only place Python writes at runtime),
    ; then remove $INSTDIR non-recursively so shared folders like Program Files are never wiped.
    ${If} $VerifiedInstDir = 1
    ${AndIf} $INSTDIR != ""
      SetOutPath "$TEMP"
      RMDir /r /REBOOTOK "$INSTDIR\worker"
      RMDir /REBOOTOK "$INSTDIR\schemas"
      RMDir /REBOOTOK "$INSTDIR\bin"
      RMDir /REBOOTOK "$INSTDIR\resources"
      RMDir /REBOOTOK "$INSTDIR"
    ${EndIf}
  ${EndIf}
!macroend
