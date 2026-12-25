@SETLOCAL
@IF NOT DEFINED NODE_PATH (
  @SET "NODE_PATH=%~dp0\node_modules\tool\bin\node_modules;%~dp0\node_modules"
) ELSE (
  @SET "NODE_PATH=%~dp0\node_modules\tool\bin\node_modules;%~dp0\node_modules;%NODE_PATH%"
)
@IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe"  "%~dp0\..\node_modules\tool\bin\tool.js" %*
) ELSE (
  @SET PATHEXT=%PATHEXT:;.JS;=;%
  node  "%~dp0\..\node_modules\tool\bin\tool.js" %*
)
