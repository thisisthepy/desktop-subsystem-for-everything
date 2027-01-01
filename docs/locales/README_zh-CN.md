<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX 徽标">

# Desktop Subsystem for Everything

**让其他操作系统的应用成为真正的桌面窗口：真正的客户机操作系统，没有 VM。**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · **简体中文** · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX 是一个独立的开源项目。
> 它与 Microsoft、Apple、Canonical 或 Linux Foundation 没有关联，也未获得它们的认可或赞助。
> 参见[商标](#商标)。

## 这是什么

DSX 在您的桌面上运行另一个操作系统的应用，每个应用显示在自己的主机窗口中，
其下是该系统真正的内核和真正的库。
它介于虚拟机监控程序和兼容层之间：它不是虚拟机，也不像 Wine 那样重新实现客户机系统。

**状态。** DSX 处于第一个预发布版本 [v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1)。
DSL 可运行 Linux 应用。
DSW 和 DSG 还不能运行任何应用：它们的安装程序仅供查看，`dsw-kernel` 和 `dsg-kernel` 在终端中启动各自的内核。

**DSA 2.0 来了。** 它采用不使用虚拟机的新架构：应用在真正的 Linux 内核上作为普通的主机进程运行，直接使用主机的内存、文件和设备。介绍该架构的论文将在 arXiv 上公开。

## 客户机系统

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL 徽标"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;发行版，&nbsp;默认为&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW 徽标"><br><b>DSW</b><br>Windmill<br><sub>运行为&nbsp;Microsoft&nbsp;Windows&nbsp;构建的应用</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG 徽标"><br><b>DSG</b><br>Galápagos<br><sub>运行为&nbsp;macOS&nbsp;和&nbsp;iOS&nbsp;构建的应用</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>主机：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>主机：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>主机：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

目前的构建面向 Windows、macOS 和 Linux。Android 和 WASM（网页浏览器）是计划支持的主机，还没有对应的构建。

- **Windmill**：风车的叶片形状像窗框，并且会转动：Windows 应用在另一个系统上运行。
- **Galápagos**：macOS 内核部分名为 Darwin，取自查尔斯·达尔文，而加拉帕戈斯是达尔文观察进化的群岛。就像彼此分隔的岛屿，每个应用在自己的隔离区中运行。

Android 应用在姊妹项目 [Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android) 中运行。
当客户机和主机是同一个系统时，产品就是沙盒，其应用的名称后带有 ` (Sandbox)`。

## 架构

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX 架构：隔离区中的客户机进程，作为一个主机进程运行的真正内核，在 HAL 之后通过主机自身 API 使用的设备" width="860">
</p>

## 有何不同

- **真正的内核作为一个主机进程运行。** 对 Linux 而言，只有内核的 `arch/` 是新的，其上的一切都是真正的内核。DSG 运行真正的 XNU。DSW 如何运行 Windows 仍在决定中。
- **每个客户机进程都是一个带隔离区的主机进程。** CPU 的虚拟化功能捕获未经修改的应用代码发出的每一个系统调用，并交给内核进程。隔离区中没有内核，因此没有要启动的 VM。
- **内存属于主机。** 没有固定的 VM 内存，没有启动时的预留，也没有第二份文件缓存：应用内存就是普通的主机进程内存，由主机压缩和回收，任务管理器会显示每个客户机进程。
- **设备的使用方式与任何主机程序相同。** 内核进程在 HAL 之后调用主机自身的 API，因此没有设备直通，也没有虚拟硬件。客户机应用打开设备时，设备在主机上打开；应用关闭时即释放；主机应用与它共享设备的方式，和主机应用之间一样。图形交给主机的 Vulkan，读取文件不经过 9p 或 SMB，网络使用主机的套接字。
- **客户机窗口保留自己的外观，并获得主机的窗口功能**，例如贴靠布局、窗口菜单和任务栏预览。客户机桌面也可以作为第二屏幕显示。

## 版本支持

### DSL

DSL 自带内核，并在其上运行发行版的用户空间。
默认发行版 Ubuntu 自 24.04 LTS 起受支持，还可以添加 Debian 和 Fedora。
当发布方结束某个版本的标准支持时，该版本即从列表中移除。
以 `.wsl` 文件形式提供的发行版用 `dsl install --from-file <file>` 安装。

桌面环境（DE）添加到已安装的发行版中：GNOME、KDE Plasma、Zorin OS Core 和 Wild OS（测试版）。
`dsl desktop <distribution>` 会列出它们。
它们都运行在该发行版的内核上，因此添加桌面环境不会启动第二个内核。
Zorin OS Core 和 Wild OS 面向 x86_64 电脑。

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL 支持 Ubuntu 24.04 LTS 和 26.04 LTS、Debian 13 以及 Fedora Linux 45" width="860">
</p>

### DSW

DSW 选择它运行的 Windows 版本，并且不修改其任何文件。

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW 支持 26H2 版本" width="860">
</p>

DSW 不附带 Windows。您通过 DSW 从 Microsoft 下载它，Windows 许可证和激活归您所有。

### DSG

DSG 在一个固定的发布版本上给 XNU 打补丁，并运行与之匹配的 macOS 用户空间。

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG 支持 macOS 27" width="860">
</p>

## 参与贡献

DSX 还很年轻，仍在稳定化阶段，因此无论您手头是否有修复方法，每一份报告都有帮助。

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="提交议题" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="加入 Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **发现了错误或有新想法？**
  [提交议题](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new)。
  请说明您做了什么、发生了什么，并附上子系统（DSL、DSW 或 DSG）、您的主机系统及其版本，以及客户机版本。
- **请标记负责人。** 报告错误时，请提及相应部分的负责人：[@b-re-w](https://github.com/b-re-w)（DSX Core、DSA）、[@sung0911](https://github.com/sung0911)（DSA）、[@nrono](https://github.com/nrono)（DSW）、[@jookite](https://github.com/jookite)（DSG）。
- **想先问问或只是聊聊？** 欢迎来
  [Discord](https://discord.gg/MtpQnR4eQQ)。
  问题、您想运行的应用以及早期反馈，在那里都很受欢迎。
- **要提交修改？** 开发在 `develop` 分支上进行；版本在 `preview` 上准备，`main` 展示已发布的代码。
  错误修复请向 `preview` 提交拉取请求，新功能请向 `develop` 提交，每个提交只包含一个逻辑修改，
  每项行为变化都要附带测试。
  生成的协议代码绝不手动编辑。
  请不要在文本中使用破折号（em dash）：仓库检查会拒绝它们。
- **我们的工作方式。** 我们同时采用三种实践：
  - **SDD (Spec Driven Development)**： 先写下并确认需求，再写代码。
  - **TDD (Test Driven Development)**： 先写一个失败的测试，再用改动让它通过。
  - **NDD (No-Drift Development)**： 功能分支立即合并到 `develop`，尚缺的部分在新分支上修复。只有会破坏其他工作的分支才保持开启，并持续把 `develop` 合并进来。

## 许可证

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)。
每个第三方组件都保留其自己的许可证。

在 Windows 主机上，`\\dsx` 中的客户机文件通过 WinFsp 显示：
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## 商标

Linux 是 Linus Torvalds 在美国和其他国家/地区的注册商标。
Microsoft 和 Windows 是 Microsoft 集团公司的商标。
Apple、macOS 和 iOS 是 Apple Inc. 在美国和其他国家/地区注册的商标。
iOS 是 Cisco 在美国和其他国家/地区的商标或注册商标，经许可使用。
Ubuntu 是 Canonical Ltd. 的注册商标。
Android 是 Google LLC 的商标。
DSX 与上述任何一方都没有关联，也未获得其认可或赞助。

## Star 历史

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-everything 的 Star 历史" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
