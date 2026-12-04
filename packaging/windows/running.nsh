; Closes a running Janjinha before the files are copied.
;
; An update starts "Setup.exe /S" while the Janjinha that downloaded it may
; still be closing. A silent install skips every file in use and still exits
; with 0, so the old Janjinha.exe stayed and reopened as the old version.
; The installer waits for $INSTDIR\Janjinha.exe to be free, then ends what
; still runs it; "AllowSkipFiles off" makes a file that stays busy fail the
; install instead of skipping it.

!ifndef JANJINHA_EXE
  !define JANJINHA_EXE "Janjinha.exe"
!endif
!ifndef JANJINHA_CLOSE_WAIT
  !define JANJINHA_CLOSE_WAIT 40 ; checks 500 ms apart before ending it
!endif
!ifndef JANJINHA_KILL_WAIT
  !define JANJINHA_KILL_WAIT 20 ; checks 500 ms apart after ending it
!endif

Function CloseRunningJanjinha
  Push $0
  Push $1
  IfFileExists "$INSTDIR\${JANJINHA_EXE}" 0 free
  StrCpy $0 0
  closing:
    ; A running executable cannot be opened for writing.
    ClearErrors
    FileOpen $1 "$INSTDIR\${JANJINHA_EXE}" a
    IfErrors 0 opened
    IntCmp $0 0 0 waiting waiting
    IfSilent waiting
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "O Janjinha está aberto. Clique em OK para fechá-lo e continuar a instalação." IDOK end
    Abort "O Janjinha continua aberto."
  waiting:
    IntOp $0 $0 + 1
    IntCmp $0 ${JANJINHA_CLOSE_WAIT} end 0 end
    Sleep 500
    Goto closing
  end:
    DetailPrint "Fechando o Janjinha aberto"
    ExecShellWait "" "$SYSDIR\taskkill.exe" "/F /IM ${JANJINHA_EXE}" SW_HIDE
    StrCpy $0 0
  ended:
    ClearErrors
    FileOpen $1 "$INSTDIR\${JANJINHA_EXE}" a
    IfErrors 0 opened
    IntOp $0 $0 + 1
    IntCmp $0 ${JANJINHA_KILL_WAIT} free 0 free
    Sleep 500
    Goto ended
  opened:
    FileClose $1
  free:
  Pop $1
  Pop $0
FunctionEnd
