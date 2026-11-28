@echo off
chcp 65001 >nul
setlocal
set "SRC_DIR=%~dp0"
if "%COMFYUI_DIR%"=="" set "COMFYUI_DIR=G:\ComfyUI_windows_portable"
set "CUSTOM_NODES=%COMFYUI_DIR%\ComfyUI\custom_nodes"

echo [1/3] 同步极速单路编码与无压缩直存节点...
copy /Y "%SRC_DIR%portrait_erase_fast_nodes.py" "%CUSTOM_NODES%\portrait_erase_fast_nodes.py" >nul

echo [2/3] 同步 VOSR 2.0 显存自适应配置文件与调度补丁...
if exist "%CUSTOM_NODES%\ComfyUI-VOSR2" (
    copy /Y "%SRC_DIR%vosr2_perf.json" "%CUSTOM_NODES%\ComfyUI-VOSR2\vosr2_perf.json" >nul
    copy /Y "%SRC_DIR%vosr2_inference_patch.py" "%CUSTOM_NODES%\ComfyUI-VOSR2\inference.py" >nul
    echo     已更新 ComfyUI-VOSR2 自适应配置与推理调度！
) else (
    echo [WARN] 未检测到 %CUSTOM_NODES%\ComfyUI-VOSR2，跳过 VOSR2 配置同步。
)

echo [3/3] 完成！请重启 ComfyUI 使新节点生效（之后修改 vosr2_perf.json 均支持热加载，无需重启）。
pause
