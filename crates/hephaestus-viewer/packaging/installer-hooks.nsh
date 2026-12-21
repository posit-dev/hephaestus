; Registers the Explorer shell extensions after the app is installed, and
; removes them on uninstall. Referenced from `tauri.conf.json` as
; `bundle.windows.nsis.installerHooks`.
;
; The DLL carries its own registration — `regsvr32` calls its
; `DllRegisterServer`, which writes the class keys, the two `ShellEx` slots
; under `.hep`, and the HKLM preview-handler list. That is why there are no
; `WriteRegStr` lines here: keeping the registry layout in one place, next to
; the code that depends on it, is worth more than doing it in NSIS.
;
; `/s` is silent — an installer must not pop a dialog. Registration failure
; is fatal, though: the install is per-machine (`bundle.windows.nsis.installMode`
; in `bundle-windows.conf.json`) precisely because the class keys and the
; preview-handler list live in HKLM, so a failed `regsvr32` means the shell
; extensions are not there and the user should be told, not left to find out.
;
; The installer is a 32-bit process. A plain `$SYSDIR\regsvr32.exe` would be
; redirected by WoW64 to the 32-bit regsvr32, which registers into the 32-bit
; registry view and cannot load the x64 DLL. `$WINDIR\Sysnative` is the
; redirection-free path to the 64-bit `System32`.
;
; `DllUnregisterServer` removes the class keys and the `.hep` ShellEx slots but
; not the preview-handler list *value* under HKLM\...\PreviewHandlers, so
; uninstall deletes that value itself, in the 64-bit registry view.
;
; UNTESTED. Nobody has run a Windows build. See
; ../../hephaestus-explorer/AGENTS.md.

!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "Registering Explorer shell extensions..."
  nsExec::ExecToLog '"$WINDIR\Sysnative\regsvr32.exe" /s "$INSTDIR\hephaestus_explorer.dll"'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_OK|MB_ICONSTOP "Registering the Explorer shell extensions failed (regsvr32 exit code $0). Thumbnails and the preview pane would be unavailable, so installation is being cancelled. Run the installer as an administrator."
    Abort
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Unregistering Explorer shell extensions..."
  nsExec::ExecToLog '"$WINDIR\Sysnative\regsvr32.exe" /s /u "$INSTDIR\hephaestus_explorer.dll"'
  Pop $0
  ${If} $0 != 0
    DetailPrint "Shell extension unregistration failed ($0); continuing with uninstall."
  ${EndIf}
  ; CLSID_PREVIEW_HANDLER in hephaestus-explorer/src/lib.rs.
  SetRegView 64
  DeleteRegValue HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\PreviewHandlers" "{7E1B4C2B-9D3F-4A61-8B52-6C0E9A47D310}"
  SetRegView 32
!macroend
