; Lets friends' packets reach Janjinha.exe through Windows Firewall.
;
; Windows asks once, the first time Janjinha listens. "Allow" only covers
; private networks unless the user ticks public ones too, and Windows marks
; many home networks as public; "Cancel" adds rules that block Janjinha, and
; a block rule wins over any allow rule. Hole punching gets through either
; way (the reply comes from where Janjinha sent), but a friend whose router
; lets nothing in only reaches this PC through a port the router opened,
; and that packet arrives unasked: Windows must let it in.
;
; The installer runs as administrator, so it replaces every inbound and
; outbound rule for this Janjinha.exe with one that allows UDP on every
; network profile. Janjinha only listens on UDP (TCP stays on 127.0.0.1).
; A stopped firewall service or another firewall makes netsh fail, and the
; install goes on.

!ifndef JANJINHA_EXE
  !define JANJINHA_EXE "Janjinha.exe"
!endif
!ifndef JANJINHA_FIREWALL_RULE
  !define JANJINHA_FIREWALL_RULE "Janjinha - amigos (UDP)"
!endif

Function AllowJanjinhaThroughFirewall
  Push $0
  DetailPrint "Liberando o Janjinha no firewall do Windows"
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name=all program="$INSTDIR\${JANJINHA_EXE}"'
  Pop $0
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall add rule name="${JANJINHA_FIREWALL_RULE}" dir=in action=allow program="$INSTDIR\${JANJINHA_EXE}" protocol=UDP profile=any edge=deferuser enable=yes'
  Pop $0
  StrCmp $0 "0" allowed
    DetailPrint "O firewall do Windows não aceitou a regra (código $0)"
  allowed:
  Pop $0
FunctionEnd

Function un.RemoveJanjinhaFromFirewall
  Push $0
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name=all program="$INSTDIR\${JANJINHA_EXE}"'
  Pop $0
  Pop $0
FunctionEnd
