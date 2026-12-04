VK-Cool GPUI — 独立 Rust 原生版本

运行：项目根目录下的 dist\vk-cool-gpui.exe；进入 dist 文件夹后直接双击该 exe。
图标沿用原版；更新后需要从新程序托盘选择退出，再重新打开，关闭设置窗口只会进入后台。
开发：cargo run
发布构建：cargo build --release --locked
测试：cargo test --lib -- --test-threads=1

界面采用 GPUI Kit 0.12，通过 Windows 原生 GPU 后端绘制；应用无 Tauri、WebView、Node 或 JavaScript 运行时。
图片、GIF、像素合成与 USB 协议在 Rust 内实现。视频默认沿用 FFmpeg，兼容更多编码；用户可在界面切换 Windows Media Foundation 原生解码，原生方式支持范围取决于系统编码器。
支持指定自己的 ffmpeg.exe；优先使用应用旁的 ffmpeg.exe，其次沿用 C:\tools\ffmpeg\bin\ffmpeg.exe 或 PATH 中的版本。
FFmpeg 是独立外部工具，应用本体仍为 Rust 原生程序。性能报告分别列出应用体积与 FFmpeg 工具体积。

首次启动为本地双屏预览：360×960 条屏默认旋转为 960×360，另一块为 320×240。
这两个尺寸是预览设备。连接实体屏后，以设备枚举得到的真实尺寸为准，不会强行套用 480×480。
选择屏幕后，媒体、主题和方向单独保存。支持自动、横屏、竖屏和反向；图片/视频按比例裁切填满画布。
支持原生文件选择和拖入媒体，六套主题、亮度、帧率、监控叠加、RGB/BGR 校准、托盘后台与唤醒。
关闭设置会释放整个 GPUI 界面及图形资源，保留同一进程内的推屏引擎；托盘菜单或再次启动程序可重新打开。
也可用 vk-cool-gpui.exe --silent 直接进入低内存后台。
默认不打开 USB。需要输出实体屏时，先退出旧 VKtool，再点击“连接 USB 屏幕”；断开后每三秒重试。可点击连接按钮释放 USB，回到本地预览。
检测到旧版单实例锁时拒绝连接；已连接时若检测到旧版启动，会释放 USB。两程序不应同时控制同一块设备。

独立配置：%LOCALAPPDATA%\VK-Cool-GPUI\config.json
旧配置 %LOCALAPPDATA%\VK-Cool-Lite 不会被读取或写入。
没有修改旧项目、驱动、桌面快捷方式或开机启动项。
CPU 温度可能需要管理员权限或原项目所用的 PawnIO；相关安装/提权只有点击界面按钮后才会触发。

基准测试：
  .\target\release\vk-cool-gpui.exe --make-fixtures D:\skPj\VKCooler\vk-cool-gpui\benchmarks\fixtures
  python benchmarks\run.py --repeats 3 --seconds 12 --warmup 3
  .\target\release\vk-cool-gpui.exe --bench-render benchmarks\results\render.json
首次准备 FFmpeg：python tools\setup_ffmpeg.py（只下载到本目录，不修改系统 PATH）。
需要 Python psutil；它只用于测量，不是应用运行依赖。
benchmarks\tauri-baseline 是旧版的独立基准副本，硬件访问已禁用。其 JavaScript 和 Node 构建依赖只属于对照程序。
报告、原始测量和环境信息位于 benchmarks\results。报告明确区分真实测量、未测试功能及比较限制。
