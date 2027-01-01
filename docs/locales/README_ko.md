<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX 로고">

# Desktop Subsystem for Everything

**다른 운영체제의 앱을 진짜 데스크톱 창으로: 진짜 게스트 OS, VM 없이.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · **한국어** · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX는 독립 오픈 소스 프로젝트입니다. Microsoft, Apple, Canonical, Linux Foundation과
> 제휴하거나 그들의 보증, 후원을 받지 않습니다. [상표](#상표)를 참고하십시오.

## 무엇인가

DSX는 다른 운영체제의 앱을 앱마다 호스트 창 하나로 데스크톱에 띄웁니다. 그 아래에는 그
운영체제의 진짜 커널과 진짜 라이브러리가 있습니다. DSX는 하이퍼바이저와 호환 레이어 사이에
있습니다. 가상 머신이 아니고, Wine처럼 게스트를 다시 구현하지도 않습니다.

**상태.** DSX는 첫 사전 릴리스인 [v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1)이 나왔습니다.
DSL은 Linux 앱을 돌립니다. DSW와 DSG는 아직 앱을 돌리지 못합니다. 살펴볼 수 있도록 설치 파일은 있고,
터미널에서 `dsw-kernel`과 `dsg-kernel`로 각자의 커널을 켭니다.

**DSA 2.0이 나왔습니다.** 가상 머신이 없는 새로운 아키텍처를 적용했습니다. 앱이 진짜 Linux 커널 위에서
평범한 호스트 프로세스로 돌고, 호스트의 메모리와 파일, 장치를 그대로 씁니다. 아키텍처를 발표하는 논문은
arXiv에 공개할 예정입니다.

## 게스트

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL 로고"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;배포판,&nbsp;기본은&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW 로고"><br><b>DSW</b><br>Windmill<br><sub>Microsoft&nbsp;Windows용&nbsp;앱&nbsp;실행</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG 로고"><br><b>DSG</b><br>Galápagos<br><sub>macOS와&nbsp;iOS용&nbsp;앱&nbsp;실행</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>호스트:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>호스트:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>호스트:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

지금 나와 있는 빌드는 Windows, macOS, Linux용입니다. Android와 WASM(웹 브라우저) 호스트는 계획
단계이고 아직 빌드가 없습니다.

- **Windmill**: 풍차의 날개는 창틀처럼 생겼고 돌아갑니다. Windows 앱이 다른 운영체제 위에서
  돌아간다는 뜻입니다.
- **Galápagos**: macOS의 커널 쪽 이름 Darwin은 찰스 다윈에서 왔고, 갈라파고스는 다윈이 진화를
  관찰한 섬들입니다. 따로 떨어진 섬처럼 앱마다 자기 칸에서 돕니다.

Android 앱은 형제 프로젝트인
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android)에서
돕니다. 게스트와 호스트가 같은 운영체제이면 제품은 샌드박스가 되고, 그 앱은 이름 뒤에
` (Sandbox)`를 붙입니다.

## 구조

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX 구조: 격리 칸 안의 게스트 프로세스, 호스트 프로세스 하나로 도는 진짜 커널, HAL 뒤에서 호스트의 API로 쓰는 장치" width="860">
</p>

## 무엇이 다른가

- **진짜 커널이 호스트 프로세스 하나로 돕니다.** Linux는 커널의 `arch/`만 새로 만들고, 그
  위는 모두 진짜 커널입니다. DSG는 진짜 XNU를 돌립니다. DSW가 Windows를 어떻게 돌릴지는
  아직 정하는 중입니다.
- **게스트 프로세스마다 격리 칸이 붙은 호스트 프로세스 하나입니다.** CPU의 가상화 기능이
  고치지 않은 앱 코드의 시스템 콜을 빠짐없이 잡아 커널 프로세스로 넘깁니다. 격리 칸에는
  커널이 없으므로 부팅할 VM이 없습니다.
- **메모리는 호스트의 것입니다.** 고정 VM 메모리, 부팅 예약, 두 번째 파일 캐시가 없습니다.
  앱 메모리는 호스트 프로세스의 일반 메모리이고, 호스트가 압축하고 줄이며, 작업 관리자에
  게스트 프로세스마다 보입니다.
- **장치는 다른 호스트 프로그램이 쓰듯 씁니다.** 커널 프로세스가 HAL 뒤에서 호스트의 API를
  그대로 부르므로, 장치를 넘기는 단계도 가상 하드웨어도 없습니다. 게스트 앱이 장치를 열면
  호스트에서 열고 닫으면 놓으며, 호스트 앱과는 호스트 프로그램끼리처럼 함께 씁니다. 그래픽은
  호스트의 Vulkan으로 가고, 파일은 9p나 SMB 없이 읽으며, 네트워크는 호스트 소켓을 씁니다.
- **게스트 창은 자기 모양을 지키면서 호스트의 창 기능을 얻습니다.** 스냅 레이아웃, 창
  메뉴, 작업 표시줄 미리 보기 같은 기능입니다. 게스트 바탕화면을 두 번째 화면으로 띄울 수도
  있습니다.

## 버전 지원

### DSL

DSL은 커널을 직접 싣고, 그 위에서 배포판의 사용자 영역을 돌립니다. 기본 배포판인 Ubuntu는
24.04 LTS부터 지원하고, Debian과 Fedora를 더할 수 있습니다. 배포판을 내는 곳의 표준 지원이 끝난
버전은 목록에서 빠집니다. `.wsl` 파일로 나오는 배포판은 `dsl install --from-file <파일>`로
설치합니다.

설치한 배포판에 데스크톱 환경(DE)을 추가할 수 있습니다. GNOME, KDE Plasma, Zorin OS Core, Wild OS(베타)가
있고, `dsl desktop <배포판>`이 목록을 보여 줍니다. 모두 그 배포판의 커널을 함께 쓰므로 DE를 추가해도 커널이
하나 더 켜지지 않습니다. Zorin OS Core와 Wild OS는 x86_64 PC용입니다.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL은 Ubuntu 24.04 LTS와 26.04 LTS, Debian 13, Fedora Linux 45를 지원합니다" width="860">
</p>

### DSW

DSW는 자기가 돌릴 Windows 빌드를 정하고, 그 파일을 고치지 않습니다.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW는 26H2를 지원합니다" width="860">
</p>

DSW는 Windows를 싣지 않습니다. 사용자가 DSW를 통해 Microsoft에서 받고, Windows 라이선스와
정품 인증은 사용자 몫입니다.

### DSG

DSG는 고정된 XNU 판에 패치를 적용하고, 그 판에 맞는 macOS 사용자 영역을 돌립니다.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG는 macOS 27을 지원합니다" width="860">
</p>

## 기여

DSX는 아직 초기이고 안정화 중이라, 고칠 방법을 몰라도 알려 주시는 것 하나하나가 큰 도움이
됩니다.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="이슈 올리기" src="https://img.shields.io/badge/GitHub-%EC%9D%B4%EC%8A%88%20%EC%98%AC%EB%A6%AC%EA%B8%B0-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Discord 참여하기" src="https://img.shields.io/badge/Discord-%EC%B0%B8%EC%97%AC%ED%95%98%EA%B8%B0-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **버그를 찾았거나 아이디어가 있나요?** [이슈를 올려 주세요](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new). 무엇을
  했고 어떻게 되었는지와 함께 서브시스템(DSL, DSW, DSG), 호스트 운영체제와 그 버전, 게스트
  버전을 적어 주세요.
- **담당자를 태그해 주세요.** 버그를 올릴 때 해당하는 부분의 담당자를 태그해 주세요.
  [@b-re-w](https://github.com/b-re-w)(DSX Core, DSA), [@sung0911](https://github.com/sung0911)(DSA), [@nrono](https://github.com/nrono)(DSW), [@jookite](https://github.com/jookite)(DSG)입니다.
- **먼저 물어보거나 이야기 나누고 싶나요?** [Discord](https://discord.gg/MtpQnR4eQQ)에 남겨 주세요. 궁금한
  점, 돌려 보려는 앱, 써 본 소감 모두 반갑습니다.
- **변경을 보내 주시나요?** 작업은 `develop` 브랜치에서 하고, 릴리스는 `preview`에서
  준비하며, `main`은 게시된 코드를 보여 줍니다.
  버그 수정 풀 리퀘스트는 `preview`로, 새 기능은 `develop`으로 열어 주세요. 커밋 하나에 논리적 변경 하나, 동작 변경마다
  테스트 하나를 둡니다. 생성된 프로토콜 코드는 손으로 고치지 않습니다. 글에 em 대시를 쓰지
  말아 주세요. 저장소 검사가 거부합니다.
- **일하는 방식.** 세 가지 개발 방법을 함께 씁니다.
  - **SDD(Spec Driven Development)**: 코드보다 요구 사항을 먼저 적고 합의합니다.
  - **TDD(Test Driven Development)**: 실패하는 테스트를 먼저 쓰고, 변경으로 통과시킵니다.
  - **NDD(No-Drift Development)**: 기능 브랜치는 바로 `develop`에 병합하고, 부족한 부분은 새 브랜치에서 고칩니다. 다른 작업을 망가뜨릴 브랜치만 열어 두며, 그동안 `develop`을 계속 병합해 받아들입니다.

## 라이선스

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
서드파티 구성 요소는 각자의 라이선스를 따릅니다.

Windows 호스트에서 게스트의 파일을 `\\dsx`에 보여 주는 데에는 WinFsp를 씁니다.
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## 상표

Linux는 미국과 그 밖의 나라에서 Linus Torvalds의 등록 상표입니다. Microsoft와 Windows는
Microsoft 그룹의 상표입니다. Apple, macOS, iOS는 미국과 그 밖의 나라에 등록된 Apple Inc.의
상표입니다. iOS는 미국과 그 밖의 나라에서 Cisco의 상표 또는 등록 상표이며 라이선스를 받아
사용합니다. Ubuntu는 Canonical Ltd.의 등록 상표입니다. Android는 Google LLC의 상표입니다.
DSX는 이들 중 누구와도 제휴하거나 보증, 후원을 받지 않습니다.

## 스타 추이

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-everything의 스타 추이" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
