@echo off
chcp 65001 >nul
setlocal enabledelayedexpansion
title PortraitErase v1.0 - Qwen-Image-2.1 (ComfyUI + SAM 3.1)

set "ROOT_DIR=%~dp0"
if "%COMFYUI_DIR%"=="" set "COMFYUI_DIR=G:\ComfyUI_windows_portable"

echo [1/3] 检测本地 ComfyUI (127.0.0.1:8188)...
curl.exe -s --max-time 2 http://127.0.0.1:8188/system_stats >nul 2>&1
if errorlevel 1 (
    if exist "%COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat" (
        echo ComfyUI 未启动，正在新窗口拉起 %COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat ...
        start "ComfyUI" /D "%COMFYUI_DIR%" cmd /c "%COMFYUI_DIR%\run_nvidia_gpu_fast_fp16_accumulation.bat"
        echo 等待 ComfyUI 初始化端口 8188（10秒）...
        timeout /t 10 /nobreak >nul
    ) else (
        echo [WARN] 未检测到运行中的 ComfyUI，且未找到 %COMFYUI_DIR%，请手动启动 ComfyUI (端口 8188)。
    )
) else (
    echo ComfyUI 8188 已在运行，直接复用现有实例！
)

echo [2/3] 检测并启动可选 FRPC 内网穿透...
if exist "%ROOT_DIR%frp\frpc.exe" (
    if exist "%ROOT_DIR%frp\frpc.toml" (
        tasklist /FI "IMAGENAME eq frpc.exe" 2>nul | find /I "frpc.exe" >nul
        if errorlevel 1 (
            start "FRPC-Tunnel" /MIN /D "%ROOT_DIR%frp" "%ROOT_DIR%frp\frpc.exe" -c "%ROOT_DIR%frp\frpc.toml"
            echo FRPC 已在后台窗口启动！
        ) else (
            echo FRPC 已在运行，直接复用现有隧道！
        )
    ) else (
        echo [INFO] 未配置 frp\frpc.toml（可参考 frp\frpc.toml.example），跳过内网穿透。
    )
) else (
    echo [INFO] 未检测到 frp\frpc.exe，跳过内网穿透。
)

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
