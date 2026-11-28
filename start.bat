@echo off
chcp 65001 >nul
setlocal
title PortraitErase v1.0 - Qwen-Image-2.1 (ComfyUI + SAM 3.1)

set "ROOT_DIR=%~dp0"
if "%COMFYUI_DIR%"=="" set "COMFYUI_DIR=G:\ComfyUI_windows_portable"

echo [1/3] 检测本地 ComfyUI 127.0.0.1:8188 ...
curl.exe -s --max-time 2 http://127.0.0.1:8188/system_stats >nul 2>&1
if not errorlevel 1 goto comfy_running

if exist "%COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat" goto start_comfy
echo [WARN] 未检测到运行中的 ComfyUI，且未找到 %COMFYUI_DIR%，请手动启动 ComfyUI（端口 8188）。
goto check_frp

:start_comfy
echo ComfyUI 未启动，正在新窗口拉起 %COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat ...
start "ComfyUI" /D "%COMFYUI_DIR%" cmd /c "%COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat"
echo 等待 ComfyUI 初始化端口 8188（10秒）...
timeout /t 10 /nobreak >nul
goto check_frp

:comfy_running
echo ComfyUI 8188 已在运行，直接复用现有实例！

:check_frp
echo [2/3] 检测并启动可选 FRPC 内网穿透...
if not exist "%ROOT_DIR%frp\frpc.exe" goto no_frp_exe
if not exist "%ROOT_DIR%frp\frpc.toml" goto no_frp_cfg
tasklist /FI "IMAGENAME eq frpc.exe" 2>nul | find /I "frpc.exe" >nul
if not errorlevel 1 goto frp_running
start "FRPC-Tunnel" /MIN /D "%ROOT_DIR%frp" "%ROOT_DIR%frp\frpc.exe" -c "%ROOT_DIR%frp\frpc.toml"
echo FRPC 已在后台窗口启动！
goto start_server

:frp_running
echo FRPC 已在运行，直接复用现有隧道！
goto start_server

:no_frp_cfg
echo [INFO] 未配置 frp\frpc.toml（可参考 frp\frpc.toml.example），跳过内网穿透。
goto start_server

:no_frp_exe
echo [INFO] 未检测到 frp\frpc.exe，跳过内网穿透。

:start_server
echo [3/3] 启动 PortraitErase v1.0 Rust 服务...
echo 局域网访问地址（端口 3000）：
for /f "tokens=2 delims=:" %%a in ('ipconfig ^| findstr /C:"IPv4"') do (
    for /f "tokens=* delims= " %%b in ("%%a") do (
        echo   http://%%b:3000
    )
)
echo.

"%ROOT_DIR%target\release\portrait-erase.exe"
pause
