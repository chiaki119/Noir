<p align="center"><img src="docs/media/noir.png" width="64" height="64" alt=""></p>
<h1 align="center">Noir</h1>
<p align="center">一款安静的 Windows 图片查看器。单文件便携，内置 RAW 显影。</p>
<p align="center">
  <a href="https://github.com/chiaki119/Noir/releases/download/v0.4.0/Noir.exe"><strong>下载 Windows x64 版 v0.4.0</strong></a> &nbsp; · &nbsp;
  <a href="https://github.com/chiaki119/Noir/releases/tag/v0.4.0">版本说明与校验文件</a> &nbsp; · &nbsp;
  <a href="README.md">English</a>
</p>

![Noir 打开一张街道晚霞照片，底部浮动工具栏可见](docs/media/noir-at-dusk.jpg)

<sub>Noir 实际窗口 · 摄影 © chiaki119</sub>

打开照片，移开鼠标，控件渐隐，纯黑背景上只留下画面。滚动滚轮放大，或把指针放在想检查的地方，按住 **Z** 查看对焦。松开就回到原位，再用方向键翻看同一目录里的照片。

Noir 用 Rust 编写，采用原生 Win32 窗口。程序以只读方式打开图片，在内存中缓存相邻照片。旋转和 RAW 显影都不会修改原图或元数据。无需导入图库、登录账号或运行后台服务。

## 开始使用

在 Windows 10 或 11 的 x64 设备上运行 **Noir.exe** 即可。也可以下载含中英文使用指南和许可声明的 [ZIP 便携包](https://github.com/chiaki119/Noir/releases/download/v0.4.0/Noir-0.4.0-windows-x64.zip)，解压到任意目录。只带走 EXE 也能用，无需安装程序、系统 RAW 扩展或另装 Visual C++ 运行库。

v0.4.0 尚未进行代码签名。可在 PowerShell 中运行 `Get-FileHash .\Noir.exe -Algorithm SHA256`，与 [SHA256SUMS.txt](https://github.com/chiaki119/Noir/releases/download/v0.4.0/SHA256SUMS.txt) 中对应的记录核对。

## 操作指南

拖入照片或文件夹、按 **Ctrl+O**，或通过路径启动，例如 `Noir.exe ".\Pictures\Dusk.jpg"`。同时打开多个文件时，只在选中的照片之间翻页。要浏览当前照片所在的整个文件夹，右击选择**浏览所在文件夹的全部图片**。

鼠标移到窗口底部可显示工具栏，拖动顶部可移动窗口，按 **F1** 查看快捷键。界面随 Windows 显示语言切换简体中文或英语。

| 功能 | 鼠标或键盘 |
| --- | --- |
| 打开图片 · 查看快捷键 | **Ctrl+O** · **F1** 或 **?** |
| 以指针为中心缩放 · 平移 | 滚轮 · 按住左键拖动 |
| 平移窗口宽度或高度的 10% · 微调一个屏幕像素 | **Shift+方向键** · **Ctrl+方向键** |
| 在适应窗口和指针处的实际像素之间切换 | 双击 |
| 临时查看指针处的 100% 细节，已是 100% 时查看全图 | 按住 **Z**，松开回到原位 |
| 适应窗口，小图不放大 · 实际像素 | 中键或 **0** · **1** |
| 以窗口中心缩放 | **+** / **−** |
| 上一张 · 下一张 | **←** / **→**、Page Up / Page Down、退格 / 空格、鼠标侧键 |
| 第一张 · 最后一张 | Home / End |
| 翻图时保留倍率、相对中心位置和旋转方向 | **L** |
| 将画面向右或向左旋转 90° | **R** · **Shift+R** |
| 全屏 | **F**、F11、Enter 或 Alt+Enter |
| 收起快捷键面板、退出全屏或关闭窗口 | Esc |
| 查看文件信息、缩放比例和可用的拍摄参数 | **I** |
| 查看亮度直方图、纯黑和纯白像素占比 | **H** |
| 播放或暂停 GIF 动图 | **P** |
| 切换透明区域的黑底或白底 | **T** |
| 相机内嵌 JPEG · RAW 显影 | **C** · **D** |
| 重新加载并扫描文件夹或选集 | F5 |

比较连拍照片的对焦时，先按 **1** 查看实际像素，拖到主体位置，按 **L** 锁定视角，再用方向键翻页。再次按 **L** 后，后续照片会自动适应窗口。重新打开一组图片会解除锁定。

**H** 统计已解码的整幅图像，包括窗口之外的部分。显示缩小版时会标明“预览”，全透明像素不参与统计。纯黑和纯白占比来自显影或转换后的 sRGB 画面，无法直接判断 RAW 传感器是否发生曝光溢出。

## 格式与色彩

**常用图片**支持 JPEG、PNG、BMP、TIFF、GIF、ICO 和 JPEG XR。WebP、HEIF/HEIC 和 AVIF 取决于已安装的 Windows 编解码器。多页文件和其他格式的动图显示首帧，图标优先显示大尺寸版本。

**GIF 动图**打开时停在首帧，按 **P** 开始播放或暂停。按 **H** 会暂停在当前帧，方便检查。播放上限为 32 MiB、4,096 帧，画布最多 8,388,608 像素，单边最长 16,384 像素。

**RAW** 默认进入 **D** 模式，由 CPU 直接显影传感器数据。适应窗口时可先生成宽高各一半的画面，放大后再载入完整细节。部分文件支持按住 **Z** 只显影指针附近的区域。按 **C** 可查看相机内嵌 JPEG。同一窗口中的后续 RAW 照片会沿用你选择的模式。

| 格式 | 实测机型 |
| --- | --- |
| Sony ARW | DSLR-A100、α5000、α7 II、α7 III、α7 IV、α7R V、α7CR |
| Ricoh DNG | GR、GR II、GR III、GR IIIx、GR IV 彩色版 |
| Fujifilm RAF | GFX100S，14 位和 16 位无损压缩 Bayer RAF（11,648 × 8,736） |

同一台相机不同拍摄模式的支持情况可能不同，详见[压缩方式与限制](docs/raw.md)。富士显影暂不支持未压缩 RAF 或 X-Trans 传感器。其他 ARW、DNG、RAF 可尝试按 **C** 查看相机预览。本版暂不支持手机 DNG 及其他系列 RAW 的传感器显影。

RAW 显影的输入文件上限为 512 MiB，实际还受可用内存限制。GFX100S 全尺寸画面本身约占 388 MiB，解码还需要额外内存。内存紧张时，可按 **C** 尝试查看内嵌 JPEG。

Noir 识别照片方向，将支持的嵌入色彩配置转换到 SDR sRGB。相机风格、镜头校正和边缘亮度可能与机内 JPEG 不同。目前不支持 HDR 或逐显示器软打样。超大图像受[内存与尺寸限制](docs/architecture.md#color-and-scale)。

## 性能

Noir 根据当前显示器的刷新率安排缩放和拖动时的重绘。即使关闭 Windows 动画，滚轮缩放、双击过渡和工具栏渐隐也会保留。Noir 不会更改系统设置。

内存允许时，程序会沿翻页方向预读下一张。显影模式下，超过 96 MiB 的 RAW 文件会跳过预读。大幅 PNG、TIFF 和 BMP 可分段生成适窗画面，降低内存占用。[性能与测试说明](docs/performance.md)列出了 0.4.0 开发期间的实测数据、0.2.0 的历史基准和复测步骤。

## 构建

准备好 x64 MSVC 版 Rust 工具链，在 Visual Studio Build Tools 中安装“使用 C++ 的桌面开发”和包含 `rc.exe` 的 Windows SDK。CI 使用 Rust 1.101.0。请在仓库根目录运行 Cargo，以加载项目附带的相机表。

```powershell
cargo build --release --locked
.\target\release\noir.exe
```

制作分发包需要 Python 3.11 或更高版本。运行 `python tools/release.py` 后，经检查的 EXE、ZIP 和 SHA-256 校验文件会写入 `dist\`。另见[架构说明](docs/architecture.md)、[测试指南](docs/performance.md)和[相机数据来源](docs/licenses.md)。

## 许可

Noir 采用 [MIT 许可](LICENSE)。程序和 ZIP 均包含[第三方许可声明](THIRD-PARTY-NOTICES.txt)。[截图中的摄影作品](docs/media/README.md)版权归 chiaki119 所有，保留所有权利，不适用软件的 MIT 许可。

This product includes DNG technology under license by Adobe.
