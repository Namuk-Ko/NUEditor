; Offers NUEditor under "Open with" for CSV and TSV files. The app that opens
; them by default stays as it is, which is why Tauri's `fileAssociations` is
; not used on Windows: it takes the default over.

!macro OFFER_FOR EXT NAME
  WriteRegStr SHCTX "Software\Classes\NUEditor.${EXT}" "" "${NAME}"
  WriteRegStr SHCTX "Software\Classes\NUEditor.${EXT}\DefaultIcon" "" "$INSTDIR\${MAINBINARYNAME}.exe,0"
  WriteRegStr SHCTX "Software\Classes\NUEditor.${EXT}\shell\open\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" "%1"'
  WriteRegStr SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "NUEditor.${EXT}" ""
!macroend

!macro WITHDRAW_FOR EXT
  DeleteRegValue SHCTX "Software\Classes\.${EXT}\OpenWithProgids" "NUEditor.${EXT}"
  DeleteRegKey SHCTX "Software\Classes\NUEditor.${EXT}"
!macroend

; Tells Explorer that the choices changed.
!macro REFRESH_EXPLORER
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro OFFER_FOR "csv" "CSV"
  !insertmacro OFFER_FOR "tsv" "TSV"
  !insertmacro REFRESH_EXPLORER
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro WITHDRAW_FOR "csv"
  !insertmacro WITHDRAW_FOR "tsv"
  !insertmacro REFRESH_EXPLORER
!macroend
