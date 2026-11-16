; Installer hooks for the per-user NSIS package.
;
; The installer has to stop the daemon and the MCP adapters before it replaces
; or removes files, because Windows will not delete or overwrite a running
; executable. They are separate processes from the app, so the installer's
; Restart Manager check for the main binary does not see them.
;
; Stopping by image name covers both layouts this installer has to handle: the
; install root, and the older %USERPROFILE%\.aissh\bin. A daemon serving another
; configuration root would be stopped as well; it can be restarted, whereas
; leaving a running helper behind makes the upgrade fail.

!macro NSIS_HOOK_PREINSTALL
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM aisshd.exe /F'
  ; An MCP client may be holding an adapter open; the old copy has to go before
  ; POSTINSTALL can remove it.
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM aissh-mcp.exe /F'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; The desktop app no longer uses the configuration's bin directory for its
  ; helpers. Remove the copies earlier versions installed there; /REBOOTOK
  ; covers a file that was still held when the stop above raced it.
  Delete /REBOOTOK "$PROFILE\.aissh\bin\aisshd.exe"
  Delete /REBOOTOK "$PROFILE\.aissh\bin\aissh-mcp.exe"

  ; Earlier installers kept the triple-suffixed helpers in $INSTDIR\binaries.
  ; The current layout puts them at the install root, so that directory is
  ; stale after an upgrade.
  Delete "$INSTDIR\binaries\*.exe"
  Delete "$INSTDIR\binaries\*"
  RMDir "$INSTDIR\binaries"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; The uninstaller cannot delete a running aisshd.exe or aissh-mcp.exe.
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM aisshd.exe /F'
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM aissh-mcp.exe /F'
!macroend
