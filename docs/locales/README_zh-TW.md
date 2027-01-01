<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX 標誌">

# Desktop Subsystem for Everything

**讓其他作業系統的應用程式成為真正的桌面視窗：真正的客體作業系統，沒有 VM。**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · **繁體中文** · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX 是獨立的開放原始碼專案。
> DSX 與 Microsoft、Apple、Canonical 或 Linux Foundation 沒有任何關聯，也未獲得其背書或贊助。
> 請參閱[商標](#商標)。

## 簡介

DSX 在您的桌面上執行另一個作業系統的應用程式，每個應用程式各有自己的主機視窗，
其下是該系統真正的核心和真正的程式庫。
它介於 Hypervisor 與相容層之間：它不是虛擬機器，也不像 Wine 那樣重新實作客體系統。

**狀態。** DSX 目前是第一個預先發行版本 [v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1)。
DSL 可執行 Linux 應用程式。
DSW 和 DSG 還不能執行任何應用程式：它們的安裝程式僅供查看，`dsw-kernel` 和 `dsg-kernel` 在終端機中啟動各自的核心。

**DSA 2.0 來了。** 它採用不使用虛擬機器的新架構：應用程式在真正的 Linux 核心上以一般的主機處理程序執行，直接使用主機的記憶體、檔案和裝置。介紹此架構的論文將在 arXiv 上公開。

## 客體系統

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL 標誌"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;發行版，&nbsp;預設為&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW 標誌"><br><b>DSW</b><br>Windmill<br><sub>執行為&nbsp;Microsoft&nbsp;Windows&nbsp;建置的應用程式</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG 標誌"><br><b>DSG</b><br>Galápagos<br><sub>執行為&nbsp;macOS&nbsp;和&nbsp;iOS&nbsp;建置的應用程式</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>主機：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>主機：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>主機：&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

目前的組建適用於 Windows、macOS 和 Linux。Android 和 WASM（網頁瀏覽器）是規劃中的主機，還沒有對應的組建。

- **Windmill**：風車的扇葉形狀像窗框，而且會轉動：Windows 應用程式在另一個系統上執行。
- **Galápagos**：macOS 的核心部分稱為 Darwin，取自查爾斯·達爾文，而加拉巴哥是達爾文觀察演化的群島。就像彼此分隔的島嶼，每個應用程式在自己的隔離區中執行。

Android 應用程式在姊妹專案 [Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android) 中執行。
當客體與主機是同一個系統時，產品就是沙箱，其應用程式的名稱後面帶有 ` (Sandbox)`。

## 架構

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX 架構：隔離區中的客體處理程序、以一個主機處理程序執行的真正核心、在 HAL 之後透過主機本身 API 使用的裝置" width="860">
</p>

## 有何不同

- **真正的核心以一個主機處理程序執行。** 就 Linux 而言，只有核心的 `arch/` 是新的，其上的一切都是真正的核心。DSG 執行真正的 XNU。DSW 如何執行 Windows 仍在決定中。
- **每個客體處理程序都是一個帶有隔離區的主機處理程序。** CPU 的虛擬化功能會攔截未經修改的應用程式碼所發出的每一個系統呼叫，並交給核心處理程序。隔離區中沒有核心，因此沒有需要開機的 VM。
- **記憶體屬於主機。** 沒有固定的 VM 記憶體、沒有開機時的保留，也沒有第二份檔案快取：應用程式記憶體就是一般的主機處理程序記憶體，由主機壓縮與回收，工作管理員會顯示每個客體處理程序。
- **裝置的使用方式與任何主機程式相同。** 核心處理程序在 HAL 之後呼叫主機本身的 API，因此沒有裝置直通，也沒有虛擬硬體。客體應用程式開啟裝置時，裝置在主機上開啟；應用程式關閉時即釋放；主機應用程式與它共用裝置的方式，和主機應用程式之間一樣。圖形交給主機的 Vulkan，讀取檔案不經過 9p 或 SMB，網路使用主機的通訊端。
- **客體視窗保有自己的外觀，並獲得主機的視窗功能**，例如貼齊版面配置、視窗功能表和工作列預覽。客體桌面也可以作為第二個螢幕顯示。

## 版本支援

### DSL

DSL 自帶核心，並在其上執行發行版的使用者空間。
預設發行版 Ubuntu 自 24.04 LTS 起受支援，還可以加入 Debian 和 Fedora。
當發行者結束某個版本的標準支援時，該版本即從清單中移除。
以 `.wsl` 檔案形式提供的發行版用 `dsl install --from-file <file>` 安裝。

桌面環境（DE）加入到已安裝的發行版中：GNOME、KDE Plasma、Zorin OS Core 和 Wild OS（測試版）。
`dsl desktop <distribution>` 會列出它們。
它們都在該發行版的核心上執行，因此加入桌面環境不會啟動第二個核心。
Zorin OS Core 和 Wild OS 適用於 x86_64 電腦。

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL 支援 Ubuntu 24.04 LTS 與 26.04 LTS、Debian 13 以及 Fedora Linux 45" width="860">
</p>

### DSW

DSW 選擇它所執行的 Windows 組建，且不變更其任何檔案。

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW 支援 26H2 版" width="860">
</p>

DSW 不附帶 Windows。您透過 DSW 從 Microsoft 下載，Windows 授權與啟用屬於您。

### DSG

DSG 在一個固定的發行版本上修補 XNU，並執行相符的 macOS 使用者空間。

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG 支援 macOS 27" width="860">
</p>

## 參與貢獻

DSX 還很年輕，仍在穩定化階段，因此每一份回報都有幫助，無論您手上是否有修正方法。

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="開啟 issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="加入 Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **發現錯誤或有想法嗎？** 請[開啟 issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new)。
  說明您做了什麼、發生了什麼，並附上子系統（DSL、DSW 或 DSG）、您的主機系統與其版本，以及客體版本。
- **請標記負責人。** 回報錯誤時，請提及相應部分的負責人：[@b-re-w](https://github.com/b-re-w)（DSX Core、DSA）、[@sung0911](https://github.com/sung0911)（DSA）、[@nrono](https://github.com/nrono)（DSW）、[@jookite](https://github.com/jookite)（DSG）。
- **想先問問看，或只是想討論一下？** 歡迎來到 [Discord](https://discord.gg/MtpQnR4eQQ)。
  不論是問題、您想執行的東西，還是初步的意見回饋，都很歡迎。
- **要送出變更嗎？** 開發工作在 `develop` 分支上進行；版本在 `preview` 上準備，`main` 展示已發布的程式碼。
  錯誤修正請針對 `preview` 開啟提取要求，新功能請針對 `develop` 開啟，每個認可只包含一項邏輯變更，並為每項行為變更附上測試。
  產生的通訊協定程式碼絕不手動編輯。
  請不要在文字中使用 em dash：存放庫檢查會拒絕它。
- **我們的工作方式。** 我們同時採用三種做法：
  - **SDD (Spec Driven Development)**： 先寫下並確認需求，再寫程式碼。
  - **TDD (Test Driven Development)**： 先寫一個失敗的測試，再用變更讓它通過。
  - **NDD (No-Drift Development)**： 功能分支立即合併到 `develop`，尚缺的部分在新分支上修正。只有會破壞其他工作的分支才保持開啟，並持續把 `develop` 合併進來。

## 授權

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)。
每個第三方元件都保有各自的授權。

在 Windows 主機上，`\\dsx` 中的客體檔案透過 WinFsp 顯示：
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## 商標

Linux 是 Linus Torvalds 在美國及其他國家/地區的註冊商標。
Microsoft 和 Windows 是 Microsoft 集團旗下公司的商標。
Apple、macOS 和 iOS 是 Apple Inc. 在美國及其他國家/地區註冊的商標。
iOS 是 Cisco 在美國及其他國家/地區的商標或註冊商標，經授權使用。
Ubuntu 是 Canonical Ltd. 的註冊商標。
Android 是 Google LLC 的商標。
DSX 與上述任何一方都沒有任何關聯，也未獲得其背書或贊助。

## Star 歷史

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-everything 的 Star 歷史" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
