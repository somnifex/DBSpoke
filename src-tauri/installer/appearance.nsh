; 保留 Tauri 的页面、安装逻辑和重启提示。语言跟随 Windows。
; NSIS 以第一个声明的语言作为回退语言。
SetFont /LANG=1033 "Segoe UI" 9
SetFont /LANG=2052 "Microsoft YaHei UI" 9
!define MUI_HEADERIMAGE_RIGHT
!define MUI_TEXTCOLOR "191A1C"
!define MUI_DIRECTORYPAGE_TEXT_TOP " "
!define MUI_PAGE_HEADER_SUBTEXT "$(^NameDA)  ·  Windows x64"
!define MUI_WELCOMEPAGE_TITLE "$(setupTitle)"
!define MUI_WELCOMEPAGE_TEXT " "
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ShowWelcome

LangString setupTitle 1033 "Install $(^NameDA)"
LangString setupTitle 2052 "安装 $(^NameDA)"
LangString finishTitle 1033 "Installation complete"
LangString finishTitle 2052 "安装完成"

; 使用对话框单位，跟随系统字体与缩放。
!macro PlaceControl handle left top width height
  System::Call '*(i ${left}, i ${top}, i ${width}, i ${height}) p.r0'
  System::Call 'user32::MapDialogRect(p $HWNDPARENT, p r0)'
  System::Call '*$0(i.r1, i.r2, i.r3, i.r4)'
  System::Free $0
  System::Call 'user32::MoveWindow(p ${handle}, i r1, i r2, i r3, i r4, i 1)'
!macroend

; SET-02：更新保留启动项，卸载只删除当前安装写入的命令，不更改 Windows 的禁用记录。
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    System::Store S
    StrCpy $0 "Software\Microsoft\Windows\CurrentVersion\Run"
    StrCpy $1 '"$INSTDIR\${MAINBINARYNAME}.exe" --autostart'
    ; 仅取 64 位视图下的 REG_SZ，不展开环境变量。长度包括 UTF-16 终止符。
    StrLen $2 $1
    IntOp $2 $2 + 1
    IntOp $2 $2 * 2
    System::Call 'advapi32::RegGetValueW(p 0x80000001, w r0, w "DBSpoke", i 0x10010002, p 0, w .r3, *i 522 r4) i.r5'
    ${If} $5 = 0
    ${AndIf} $4 = $2
    ${AndIf} $3 S== $1
      DeleteRegValue HKCU "$0" "DBSpoke"
    ${EndIf}
    System::Store L
  ${EndIf}
!macroend

Var DirectoryEdit
Var InstallerTitleFont
!macro NSIS_HOOK_PREFINISHPAGE
  BrandingText "${PRODUCTNAME} ${VERSION}"
  !undef MUI_FINISHPAGE_NOAUTOCLOSE
  !define MUI_FINISHPAGE_TITLE "$(finishTitle)"
  !define MUI_FINISHPAGE_TEXT "${PRODUCTNAME}  ${VERSION}  ·  Windows x64"

  ; 提前声明完成页控件，供下面的显示回调使用。
  !insertmacro MUI_FINISHPAGE_INTERFACE
  !define MUI_PAGE_CUSTOMFUNCTION_SHOW ShowFinish

  Function ShowWelcome
    System::Store S
    ${If} $InstallerTitleFont == ""
      CreateFont $InstallerTitleFont "$(^Font)" 17 600
    ${EndIf}
    SendMessage $mui.WelcomePage.Title ${WM_SETFONT} $InstallerTitleFont 0
    SendMessage $mui.WelcomePage.Text ${WM_SETTEXT} 0 "STR:${VERSION}  ·  Windows x64"
    SetCtlColors $mui.WelcomePage.Text "55585E" "FFFFFF"
    !insertmacro PlaceControl $mui.WelcomePage.Title 130 76 186 24
    !insertmacro PlaceControl $mui.WelcomePage.Text 130 98 186 20
    System::Store L
  FunctionEnd

  ; 目录页在首次校验路径时已创建，保留原生目录选择和空间检查。
  Function .onVerifyInstDir
    System::Store S
    FindWindow $5 "#32770" "" $HWNDPARENT
    GetDlgItem $6 $5 1019
    ${If} $6 != 0
    ${AndIf} $6 != $DirectoryEdit
      StrCpy $DirectoryEdit $6
      GetDlgItem $7 $5 1006
      ShowWindow $7 ${SW_HIDE}
      !insertmacro PlaceControl $6 9 57 208 15
      GetDlgItem $6 $5 1001
      !insertmacro PlaceControl $6 224 56 65 16
      GetDlgItem $6 $5 1020
      !insertmacro PlaceControl $6 0 41 298 41
      GetDlgItem $6 $5 1023
      !insertmacro PlaceControl $6 0 92 298 12
      GetDlgItem $6 $5 1024
      !insertmacro PlaceControl $6 0 106 298 12
      System::Call 'user32::InvalidateRect(p r5, p 0, i 1)'
    ${EndIf}
    System::Store L
  FunctionEnd

  Function ShowFinish
    IfRebootFlag done
    System::Store S
    SendMessage $mui.FinishPage.Title ${WM_SETFONT} $InstallerTitleFont 0
    SetCtlColors $mui.FinishPage.Text "55585E" "FFFFFF"
    !insertmacro PlaceControl $mui.FinishPage.Title 130 44 186 24
    !insertmacro PlaceControl $mui.FinishPage.Text 130 66 186 18
    !insertmacro PlaceControl $mui.FinishPage.Run 130 101 186 15
    !insertmacro PlaceControl $mui.FinishPage.ShowReadme 130 120 186 15
    System::Store L
    done:
  FunctionEnd
!macroend
