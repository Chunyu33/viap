!macro NSIS_HOOK_POSTINSTALL
  ${IfNot} ${Silent}
  ${AndIf} $PassiveMode != 1
    WriteRegStr HKCU "Software\com.chunyu.viap" "InstallerLanguage" "$LANGUAGE"
  ${EndIf}
!macroend
