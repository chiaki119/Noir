<p align="center"><img src="docs/media/noir.png" width="64" height="64" alt=""></p>
<h1 align="center">Noir</h1>
<p align="center">一款安静的 Windows 图片查看器。单文件便携，内置 RAW 显影。</p>
<p align="center">
  <a href="https://github.com/chiaki119/Noir/releases/latest/download/Noir.exe"><strong>下载 Windows x64 版</strong></a> &nbsp; · &nbsp;
  <a href="https://github.com/chiaki119/Noir/releases/latest">版本说明与校验文件</a> &nbsp; · &nbsp;
  <a href="README.md">English</a>
</p>

![Noir 打开一张街道晚霞照片，底部浮动工具栏可见](docs/media/noir-at-dusk.jpg)

<sub>Noir 实际窗口 · 摄影 © chiaki119</sub>

打开照片，移开鼠标，控件渐隐，纯黑背景上只留下画面。滚动滚轮靠近细节，双击查看对焦，再用方向键翻看同一目录里的照片。

Noir 用 Rust 编写，采用原生 Win32 窗口。直接从文件夹读取图片，在内存中预留少量空间给相邻照片。无需导入图库、登录账号或运行后台服务，不改动原片。

## 开始使用

在 Windows 10 或 11 的 x64 设备上运行 **Noir.exe** 即可。也可以下载含中英文使用指南和许可声明的 [ZIP 便携包](https://github.com/chiaki119/Noir/releases/download/v0.2.0/Noir-0.2.0-windows-x64.zip)，解压到任意目录。只带走 EXE 也能用，无需安装程序、系统 RAW 扩展或另装 Visual C++ 运行库。

拖入照片、按 **Ctrl+O**，或通过路径启动，例如 `Noir.exe ".\Pictures\Dusk.jpg"`。鼠标移到窗口底部可显示工具栏，拖动顶部可移动窗口，右击打开菜单。界面随 Windows 显示语言切换简体中文或英语。

本版尚未进行代码签名。可在 PowerShell 中运行 `Get-FileHash .\Noir.exe -Algorithm SHA256`，与 [SHA256SUMS.txt](https://github.com/chiaki119/Noir/releases/latest/download/SHA256SUMS.txt) 中对应的记录核对。

## 操作

| 功能 | 鼠标或键盘 |
| --- | --- |
| 以指针为中心缩放 · 平移 | 滚轮 · 按住左键拖动 |
| 在适应窗口和指针处的实际像素之间切换 | 双击 |
| 适应窗口，小图不放大 · 实际像素 | 中键或 **0** · **1** |
| 以窗口中心缩放 | **+** / **−** |
| 上一张 · 下一张 | **←** / **→**、Page Up / Page Down、退格 / 空格、鼠标侧键 |
| 第一张 · 最后一张 | Home / End |
| 全屏 | **F**、F11、Enter 或 Alt+Enter |
| 退出全屏，窗口模式下关闭 | Esc |
| 查看文件名、分辨率、图像来源和缩放比例 | **I** |
| 切换透明区域的黑底或白底 | **T** |
| 相机内嵌 JPEG · RAW 显影 | **C** · **D** |
| 重新加载并扫描目录 | F5 |

## 格式与色彩

**常用图片**支持 JPEG、PNG、BMP、TIFF、GIF、ICO 和 JPEG XR。WebP、HEIF/HEIC 和 AVIF 取决于已安装的 Windows 编解码器。动图和多页文件显示首帧，图标优先显示大尺寸版本。

**RAW** 默认进入 **D** 模式，由 CPU 直接显影传感器数据。适应窗口时可先生成宽高各一半的画面，放大后再载入完整细节。按 **C** 可查看保留机内风格的内嵌 JPEG。两种画面不会在加载中自动互换，手动选择的模式会沿用到同一窗口中的后续 RAW 照片。

| 格式 | 实测机型 |
| --- | --- |
| Sony ARW | DSLR-A100、α7 II、α7 III、α7 IV、α7R V、α7CR |
| Ricoh DNG | GR、GR II、GR III、GR IIIx、GR IV 彩色版 |

同一台相机不同拍摄模式的支持情况可能不同，详见[压缩方式与限制](docs/raw.md)。其他 ARW、DNG 可尝试按 **C** 查看相机预览。本版暂不支持手机 DNG 及其他系列 RAW 的传感器显影。

Noir 识别照片方向，将支持的嵌入色彩配置转换到 SDR sRGB。相机风格、镜头校正和边缘亮度可能与机内 JPEG 不同。目前不支持 HDR 或逐显示器软打样。超大图像受[内存与尺寸限制](docs/architecture.md#color-and-scale)。

## 性能

在 Ryzen 7 9800X3D、系统文件缓存已热的条件下，从程序入口到首张照片绘制完成的中位数为 2400 万像素 JPEG **66 毫秒**、α7 III 压缩 ARW **53 毫秒**、GR IV DNG **72 毫秒**。这些结果是单台设备的适窗实测。完整显影、镜头校正及较慢的存储设备会增加耗时。详见[测量方法与复测步骤](docs/performance.md)。

## 构建

使用 x64 MSVC 版 Rust 工具链，在 Visual Studio Build Tools 中安装“使用 C++ 的桌面开发”和包含 `rc.exe` 的 Windows SDK。CI 使用 Rust 1.101.0。请在仓库根目录运行 Cargo，以加载项目附带的相机表。

```powershell
git clone https://github.com/chiaki119/Noir.git
cd Noir
cargo build --release --locked
.\target\release\noir.exe
```

制作分发包需要 Python 3.11 或更高版本。运行 `python tools/release.py` 后，经检查的 EXE、ZIP 和 SHA-256 校验文件会写入 `dist\`。另见[架构说明](docs/architecture.md)、[测试指南](docs/performance.md)和[相机数据来源](docs/licenses.md)。

## 许可

Noir 采用 [MIT 许可](LICENSE)。程序和 ZIP 均包含[第三方许可声明](THIRD-PARTY-NOTICES.txt)。[截图中的摄影作品](docs/media/README.md)版权归 chiaki119 所有，保留所有权利，不适用软件的 MIT 许可。

This product includes DNG technology under license by Adobe.
