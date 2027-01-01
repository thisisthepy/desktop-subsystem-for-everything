# ARCHITECTURE

이 문서는 DSX의 공용 코어 `dsx/`가 어떻게 나뉘는지, 그리고 각 서브시스템이 그 위에 무엇을 더하는지를 적는다. 왜 이렇게 만드는지는 [INTENT.md](INTENT.md)에, 무엇을 약속하는지는 [SPEC.md](SPEC.md)에 있다. 이 문서에는 결정된 것만 적고, 아직 정하지 않은 것은 `PROJECT.md`에 둔다.

`dsx/`는 DSA 저장소와 이 저장소에 같은 내용으로 있다(INTENT D16). 이 저장소의 `dsx/`가 기준이다.

## 구조 개요

네 제품의 층을 같은 표 모양으로 적는다. 표에 없는 층은 아직 정하지 않은 것이다. 아래의 커널, fork, 샌드박스, 메모리 절은 DSA의 Windows 호스트를 기준으로 자세히 적는다.

#### 설치와 계정 (DSA, DSX 모두)

- 설치는 운영체제의 시스템 경로(Windows는 `Program Files`)에 한다. 사용자 경로에는 설치하지 않는다.
- 호스트의 모든 사용자가 설치된 한 벌을 함께 쓴다.
- 데이터는 사용자마다 따로 가진다.

### DSA (Android 게스트)

호스트: Windows, macOS, Linux, Android, WASM.

| 층 | 구조 |
| --- | --- |
| 커널 | 진짜 Linux 커널(binder 포함), DSA 전용. Windows와 macOS에서는 커널 프로세스 하나(Windows는 `dsa-kernel.exe`). 커널 소스의 `arch/`만 새로 작성한다. Linux와 Android 호스트에서는 게스트 커널을 두고 대부분을 호스트 커널로 통과시킨다(검사는 게스트 커널, 실행은 호스트). WASM에서는 커널을 wasm으로 빌드한다 |
| 사용자 영역 | bionic, ART, 프레임워크, 시스템 서비스를 진짜 그대로 쓴다. Android 프로세스마다 호스트 프로세스 하나 |
| 시스템 콜 전달 | Windows: 프로세스마다 붙는 WHP 격리 칸. macOS: Hypervisor.framework 격리 칸. `syscall` 명령이 그대로 걸려 커널 프로세스로 가므로 앱 코드를 고치지 않는다. Linux와 Android: 통과 |
| 앱 메모리 | 그 호스트 프로세스의 일반 메모리를 격리 칸에 연결한다. 호스트가 직접 관리한다 |
| 파일 | 커널의 파일 시스템이 호스트 파일 위에서 호스트의 캐시를 쓴다. 캐시는 하나 |
| HAL (소리, 카메라, 위치, 그래픽) | 호스트. 그래픽은 Vulkan API 원격, OpenGL ES는 그 위의 ANGLE. Linux와 Android 호스트는 GPU 장치를 통과시킨다 |
| 창 | 앱마다 호스트 창 하나. 제목 표시줄은 호스트 창의 것으로 바꾼다. 앱 런처는 없다 |
| Play 서비스 | 프로젝트가 싣지 않는다. 사용자 선택 |

격리 칸은 Android도 커널도 품지 않는다. 하는 일은 앱 코드를 고치지 않고 돌리면서 시스템 콜을 빠짐없이 잡는 것뿐이다. x86에서 `syscall` 명령(2바이트)을 점프로 바꿔 쓰기 어려운 문제도 이것으로 피한다.

### DSL (Linux 게스트)

호스트: Windows, macOS, Linux, Android, WASM. 자세한 내용은 아래 DSL 절.

| 층 | 구조 |
| --- | --- |
| 커널 | 진짜 Linux 커널. 배포판마다 하나이고, DE가 공유한다. Windows와 macOS에서는 DSA와 같은 커널 프로세스 구조. Linux와 Android 호스트에서는 게스트 커널 + 통과 |
| 사용자 영역 | 배포판의 사용자 영역을 그대로 쓴다. 배포판 이미지에는 커널이 없다. 기본은 모든 호스트에서 Ubuntu. Windows, macOS, Linux 호스트의 DE 추가 목록에서 Zorin OS(Core)를 추천하고, 다른 배포판도 추가할 수 있으며, 기본 배포판도 지울 수 있다 |
| 시스템 콜 전달 | DSA와 같다 |
| 앱 메모리 | DSA와 같다. VM 메모리 상한이 없다 |
| 파일 | 호스트 파일을 가상 파일 시스템(9p) 없이 읽고 쓴다 |
| 그래픽 | DSA와 같은 Vulkan 원격, OpenGL은 그 위 |
| GPU 연산 (CUDA) | Windows: CUDA 드라이버 API 원격(`libcuda.so`를 DSL의 것으로 바꾸고 호스트의 `nvcuda.dll`을 부른다). dxg는 쓰지 않는다. Linux: `/dev/nvidia*` 통과. macOS: CUDA 없음 |
| 창 | 게스트의 창 모양을 그대로 두고 호스트의 창 기능을 옮겨 붙인다 |
| 터미널 | Windows Terminal에 등록한다 |

### DSG (XNU 게스트, 내부 이름 Galápagos)

호스트: Windows, macOS, Linux, Android, WASM. iOS 앱도 DSG로 돈다.

| 층 | 구조 |
| --- | --- |
| 커널 | 진짜 XNU를 커널 프로세스로 둔다. DSA와 같은 구조 |
| 시스템 콜 전달 | 프로세스마다 격리 칸. BSD 시스템 콜과 Mach 트랩 모두 XNU가 처리한다. 호스트 시스템 콜로 번역하지 않는다 |
| 앱 메모리 | DSA와 같다 |
| 파일 | DSA와 같다. XNU의 파일 시스템이 호스트 파일 위에서 돈다 |
| 창 | macOS 앱: 게스트의 창 모양을 그대로 두고 호스트의 창 기능을 옮겨 붙인다. iOS 앱: 시뮬레이터 화면 없이 앱이 바로 돌고, 제목 표시줄은 macOS 창 디자인에 통합한다. 모든 호스트에서 같은 디자인이다 |

**DSG의 Metal:** darlinghq의 `indium`(Metal을 Vulkan 위에 구현, 0BSD)과 그 안의 AIR→SPIR-V 번역기 Iridium을 기반으로 하고, 그 위쪽 구현을 DSG가 쌓는다. 앱이 싣고 온 `metallib`를 번역해 호스트의 Vulkan으로 그린다. indium에 없는 기능(인자 버퍼 마무리, 레이 트레이싱, 함수 표, 메시 셰이더 등)은 DSG가 채운다.

#### DSG의 프레임워크

macOS 호스트에서는 Apple의 진짜 프레임워크를 쓴다. Windows와 Linux 호스트에서는 Apple 코드를 쓰지 않고, 앱이 기대하는 시스템을 다시 구현한다. Apple이 만든 코드는 사용자가 가져온 앱뿐이다. 앱은 Apple 프레임워크의 기호와 클래스 배치에 바로 묶여 있으므로, 다시 구현한 것은 API뿐 아니라 바이너리 수준에서 같아야 한다.

**가져다 쓰는 층** (2026-12-13 확인):

| 층 | 가져올 것 | 라이선스 |
| --- | --- | --- |
| 커널 | XNU | APSL 2.0 |
| 로더, C 라이브러리 | `dyld`, `Libc`, `libpthread`, `libmalloc`, `Libsystem` | APSL 2.0 |
| Objective-C 런타임 | `objc4` | APSL 2.0 |
| 비동기 | `libdispatch` | Apache-2.0 |
| Swift | Swift 런타임과 표준 라이브러리, swift-foundation | Apache-2.0 |
| Foundation, CoreFoundation | swift-corelibs-foundation | Apache-2.0 |
| 웹 | WebKit | 구성 요소마다 LGPL 또는 BSD |
| 글꼴과 텍스트 바탕 | HarfBuzz, FreeType | MIT, FreeType 라이선스 |
| 미디어 바탕 | FFmpeg (LGPL 빌드, GPL 부품 제외) | LGPL 2.1+ |
| Metal | `indium`, Iridium | 0BSD |

**직접 만드는 층:**

| 층 | 참고 |
| --- | --- |
| UIKit | 쓸 만한 공개 구현이 없다 |
| SwiftUI | 상태와 레이아웃은 OpenSwiftUI(MIT). 그리는 층은 DSG가 만든다 |
| Core Animation | 레이어 트리를 호스트 합성기에 넘겨 그린다 |
| CoreGraphics, CoreText | CoreText는 HarfBuzz와 FreeType 위에 |
| AppKit | GNUstep 라이브러리(LGPL)를 참고한다 |
| 오디오와 미디어 | CoreAudio, AVFoundation, VideoToolbox를 호스트 장치 위에 |
| launchd와 시스템 서비스 | Apple이 공개한 launchd와 CoreFoundation은 2021년 판에서 멈췄으므로 직접 만든다 |
| iOS 앱의 CPU | iOS 앱은 arm64뿐이므로 x86 호스트에서는 ARM 코드를 번역한다 |

**UIKit과 iOS 앱:** UIKit은 DSG가 한 번 만들고, Windows와 Linux 호스트에서 같은 것을 쓴다. UIKit은 DSG의 macOS 사용자 영역 위에 놓이므로 호스트별 코드가 없다. UIKit과 AppKit은 Core Animation, CoreGraphics, CoreText를 함께 쓴다. 목표는 macOS의 iOS 지원 층과 같이 App Store용 실기기 앱을 그대로 돌리는 것이다. macOS 호스트에서는 Apple의 UIKit으로 iOS 앱을 돌린다. Apple 시뮬레이터는 쓰지 않는다. Xcode와 Apple SDK 약관이 Apple이 아닌 하드웨어에서 실행하거나 그렇게 하도록 돕는 것을 금지하기 때문이다(2.5, 2.7조).

iCloud, App Store, 푸시처럼 Apple 서버에 묶인 기능은 제공하지 않는다. 앱은 암호가 풀린 IPA여야 한다.

**APSL 코드 다루기:** APSL 2.0은 파일 단위 카피레프트다. 고친 APSL 파일은 APSL로 남고, 배포하면 소스를 공개한다. 그래서 XNU와 `dyld` 같은 APSL 소스는 저장소에 넣지 않고, 고정된 판을 받아 와 패치를 적용한다(AOSP, gfxstream과 같은 방식). 패치는 APSL로 공개하고, DSG 자신의 코드는 별도 파일에 Apache-2.0으로 둔다.

### DSW (Windows 게스트, 내부 이름 Windmill)

호스트: Windows, macOS, Linux, Android.

| 층 | 구조 |
| --- | --- |
| 창 | 게스트의 창 모양을 그대로 두고 호스트의 창 기능을 옮겨 붙인다 |

**DSW의 커널:** 진짜 `ntoskrnl.exe`를 고치지 않고 커널 프로세스로 돌린다. 커널, 드라이버, `dwm.exe`를 비롯한 Windows의 파일을 패치하지 않고, Windows의 보호 기능을 끄지 않는다(2026-12-26 소유자 결정). Windows 앱은 앱마다 호스트 프로세스와 격리 칸에서 돌고, 사용자 영역도 진짜 Windows다. VM은 쓰지 않는다. 이 커널을 어떻게 돌릴지, 돌릴지 말지는 정하지 않았다(PROJECT Q42).

**Windows 판 통제:** Android처럼 DSW가 쓰는 Windows 빌드를 DSW가 정한다.

**Windows 받기:** Parallels와 같은 정책을 따른다. DSW는 Windows 파일을 싣거나 재배포하지 않고, 사용자가 누르는 버튼으로 Microsoft 배포 경로에서 받아 온다. Windows 라이선스와 정품 인증은 사용자 몫이다.

**선례 (2026-12-13 조사):** 진짜 `ntoskrnl.exe`를 호스트 프로세스로 돌린 공개 프로젝트는 없다. 가장 가까운 것은 둘이고, 둘 다 Microsoft 소스를 고쳐 만들었으며 공개되지 않았다.

| 선례 | 한 일 | DSW와 같은 점 |
| --- | --- | --- |
| Drawbridge (Microsoft Research, 2011) | Windows 7을 라이브러리 OS로 만들어 앱마다 피코 프로세스에서 돌림. Office가 돈다. 그래픽은 RDP | 앱마다 호스트 프로세스 |
| Xen의 Windows XP 반가상화 (Cambridge, 2003~04) | XP의 HAL과 메모리 관리를 바꿈. 간단한 사용자 프로세스까지 도달 | NT의 하드웨어 층 교체 |

다시 구현한 쪽(ring3k, Neptune OS, Wine)은 참고만 한다.

**장애물:**

- Windows 10부터 HAL 대부분이 `ntoskrnl` 안에 합쳐져 있어, 하드웨어를 만지는 코드가 커널 곳곳에 있다.
- 진짜 `win32k.sys`를 완전한 커널 밖에서 돌린 선례는 없다.
- Windows 사용권은 역공학과, Windows의 기능을 따로 떼어 쓰거나 가상화하는 것과, 기술적 제한을 우회하는 것을 금지한다(2.c절).

**커널 위의 층:**

- **win32k와 창:** 진짜 `win32k`가 창을 관리하고 그린다. DSW는 창마다의 화면을 받아 호스트 창 하나씩에 띄운다. 게스트 창 모양은 그대로 두고 호스트 창 기능을 붙인다.
- **GPU:** Windows의 커널 모드 디스플레이 드라이버 자리에 DSW 드라이버를 두고, 사용자 모드 D3D 드라이버도 DSW 것을 둔다. 명령은 호스트로 넘겨 Vulkan으로 실행한다. NVIDIA나 AMD가 자기 드라이버를 넣는 자리와 같다.
- **장치:** 디스크, 네트워크, 소리, 입력, 카메라는 Windows 드라이버 모양의 DSW 드라이버가 맡고, 드라이버는 호스트 API를 다른 호스트 프로그램처럼 부른다. 장치를 넘기는 단계와 가상 하드웨어가 없다. 파일은 호스트 파일을 바로 쓴다.

#### DSW의 창

- **창마다의 화면:** 최상위 창마다의 화면을 호스트로 넘기고 합성은 호스트가 한다. DSA에서 hwcomposer가 레이어를 넘기는 자리다. DWM(`dwm.exe`)을 고치지 않고 하는 방법은 정하지 않았다.
- **창의 정보:** 게스트 안의 DSW 에이전트(Windows 서비스)가 위치, 크기, 겹침 순서, 제목, 아이콘, 최대화와 최소화 상태, 제목 표시줄 단추 영역을 `win32k`의 창 이벤트(`SetWinEventHook`)로 받아 호스트로 보낸다.
- **제목 표시줄:** 호스트 창에는 테두리가 없고 게스트가 그린 제목 표시줄이 보인다. 단추 영역을 호스트 창의 hit test에 써서, 스냅 레이아웃, 끌기, 두 번 눌러 최대화, 창 메뉴가 호스트 방식으로 동작한다. 호스트에서 바꾼 위치와 크기는 게스트 창에 반영한다.
- **입력:** 마우스, 키보드, 터치, 펜은 DSW 입력 드라이버(HID)로 넣는다. 글자 입력은 호스트 IME로 조합하고, 게스트 안의 DSW TSF 텍스트 서비스가 받는다.
- **바탕화면:** 원하면 DWM이 합성한 게스트 바탕화면을 호스트의 두 번째 화면에 보여 준다. 그 밖으로 끌어낸 창은 호스트 창 하나가 된다.
- **모니터:** 게스트의 가상 모니터 배치, 해상도, 배율은 호스트를 그대로 따른다.

#### DSW의 GPU

Windows의 GPU 구조(사용자 모드 드라이버, `dxgkrnl`, 커널 모드 드라이버)에서 `dxgkrnl`은 진짜를 쓰고, 두 드라이버 자리에 DSW 드라이버를 둔다.

- **커널 모드 드라이버(KMD):** WDDM 드라이버로 등록한다. GPU 메모리 할당은 호스트 프로세스의 공유 메모리로 두어 호스트 Vulkan이 복사 없이 쓴다. 사용자 모드 드라이버가 만든 명령 버퍼를 링으로 호스트에 넘기고, 완료는 펜스로 돌려받는다. 드라이버는 Microsoft의 서명을 받거나 Windows의 시험 서명 모드를 쓴다.
- **사용자 모드 드라이버(UMD):**

| API | 방식 |
| --- | --- |
| Vulkan | 호스트로 그대로 원격 (DSA의 Vulkan 원격과 같은 길) |
| D3D12 | Vulkan으로 바꾼다. vkd3d-proton(LGPL-2.1)을 바탕으로 한다 |
| D3D11, D3D10, D3D9 | Vulkan으로 바꾼다. DXVK(zlib)를 바탕으로 한다 |
| OpenGL | Vulkan 위에서 |
| DirectML, 컴퓨트 | D3D12 컴퓨트를 거쳐 Vulkan 컴퓨트로 |
| CUDA | DSL과 같은 CUDA 드라이버 API 원격 |

DXVK와 vkd3d-proton은 API 흉내로 쓰지 않고, 진짜 Windows의 드라이버 자리에 들어가는 DSW 드라이버의 일부로 쓴다. vkd3d-proton은 LGPL이므로 별도 DLL로 두고 소스와 함께 배포한다.

Windows 호스트에서는 넘긴 명령을 호스트의 진짜 GPU 드라이버가 실행한다.

#### DSW의 장치와 메모리

진짜 Windows의 드라이버 자리에 DSW 드라이버를 두고, 실제 일은 호스트가 한다. 커널이 호스트 프로세스이므로 드라이버는 가상 하드웨어 없이 호스트 호출을 바로 부른다.

| 장치 | DSW 드라이버 자리 | 호스트 쪽 |
| --- | --- | --- |
| 시스템 디스크 | 저장 장치 드라이버(Storport 미니포트) | 호스트의 희소 이미지 파일 하나. NTFS는 진짜. 쓴 블록만 차지한다 |
| 사용자 파일 | 파일 시스템 리디렉터 | 호스트 폴더를 드라이브로 붙인다. 9p나 SMB 없이 호스트 파일 API를 바로 부른다 |
| 네트워크 | NDIS 미니포트 | 호스트 소켓을 쓴다. 호스트에 가상 네트워크 어댑터가 없다. 게스트는 호스트와 같은 IP를 쓴다 |
| 소리 | WaveRT 미니포트 | 호스트 오디오의 출력과 마이크 |
| 입력 | HID 미니드라이버 | 호스트 창의 마우스, 키보드, 터치, 펜 |
| 카메라 | AVStream 드라이버 | 호스트 카메라. 게스트 앱이 열 때 호스트에서 열고 닫으면 놓는다 |
| 배터리, 전원 | ACPI 배터리 드라이버 | 호스트의 배터리 상태와 전원 이벤트 |
| 시간 | 커널의 타이머 | 호스트 시계 |
| 클립보드, 끌어 놓기 | DSW 에이전트 | 호스트 클립보드와 끌어 놓기 |
| USB | USB 드라이버 | 호스트의 USB 장치를 호스트 API로 연다. 게스트 앱이 열 때 열고 닫으면 놓는다 |
| 프린터 | 프린터 드라이버 | 호스트 프린터 |

**메모리:** Windows의 메모리 관리자는 진짜이고, 그 아래 물리 메모리는 호스트 프로세스 메모리다. Windows가 비운 페이지를 커널을 고치지 않고 호스트에 돌려주는 방법은 정하지 않았다. Windows 자체의 메모리 압축은 끄고, 압축은 호스트가 한다.

Windows 호스트에서도 구조가 같다. 게스트의 NT 커널이 검사하고, 이미 허용한 일의 실행은 호스트의 커널과 드라이버로 넘긴다. Windows 위의 DSW는 DSW 샌드박스이고, 네 샌드박스의 공통 설명(X-FR-34)을 따른다. 앱이 설치하는 커널 드라이버는 게스트의 커널에 올라간다.

## 1. 전체 그림

게스트는 진짜 OS이고 VM은 없다(C1, C2). 구조는 세 가지 호스트 프로그램으로 이루어진다.

| 구성 | 하는 일 | 근거 |
|---|---|---|
| 커널 프로세스 | 게스트의 진짜 커널을 돌리는 호스트 프로세스 하나. 장치 드라이버도 이 안에 있고, 호스트 API를 다른 호스트 프로그램처럼 부른다 | D1, D5, X-FR-1, X-FR-7 |
| 게스트 프로세스마다 호스트 프로세스 하나 | 게스트의 프로세스 하나가 호스트 프로세스 하나다. 작업 관리자에 하나씩 보인다 | D2, X-FR-2 |
| 격리 칸 | 그 호스트 프로세스에 붙는 실행 공간(Windows는 WHP, macOS는 Hypervisor.framework). 앱 코드를 고치지 않고 돌리며 시스템 콜을 빠짐없이 잡아 커널 프로세스로 보낸다. 게스트 OS도 커널도 품지 않는다 | D2, X-FR-2 |

호스트 커널이 Linux인 곳(Linux, Android 호스트)에서는 격리 칸 대신 게스트 커널 + 통과를 쓴다. 검사는 게스트 커널이, 실행은 호스트 커널이 한다(D3, X-FR-4).

```mermaid
flowchart LR
  subgraph Host["호스트 OS"]
    subgraph P1["호스트 프로세스 (게스트 프로세스 하나)"]
      C1["격리 칸\n앱 코드, 붙여 준 메모리만"]
    end
    subgraph P2["호스트 프로세스 (게스트 프로세스 하나)"]
      C2["격리 칸"]
    end
    K["커널 프로세스\n진짜 게스트 커널 + DSX 드라이버"]
    W["호스트 창\n게스트 창마다 하나"]
    API["호스트 API\n파일, 소켓, GPU, 소리, 카메라, USB ..."]
  end
  C1 -- "시스템 콜" --> K
  C2 -- "시스템 콜" --> K
  K -- "호스트 프로그램처럼 부른다" --> API
  K -- "창 표면과 상태" --> W
```

샌드박스는 세 겹이다(D6). 앱과 앱 사이는 게스트 커널(SELinux, uid, seccomp 등), 앱과 호스트 사이는 격리 칸, 커널 프로세스와 호스트 사이는 AppContainer 같은 낮은 권한(X-NFR-3)이 막는다.

## 2. `dsx/`의 층

`dsx/`는 공유 아키텍처의 층마다 폴더 하나다. 게스트의 커널 자체와 사용자의 스토어 서비스는 층으로 두지 않는다. 커널은 게스트마다 진짜를 쓰고(D1), 스토어는 각 OS의 것이기 때문이다.

| 폴더 | 층 | 가진 것 | 근거 |
|---|---|---|---|
| `dsx/process/` | 호스트가 보는 게스트 사용자 영역 | 커널 프로세스를 띄우고 지키는 일, 게스트 프로세스마다 호스트 프로세스 하나와 그 격리 칸, 그 수명. 게스트 프로세스의 상태(화면 앞, 백그라운드)를 호스트의 우선순위와 메모리 우선순위로 잇는 일 | D1, D2, D4, X-FR-1, X-FR-2 |
| `dsx/syscall/` | 시스템 콜 전달 | 격리 칸에서 잡힌 시스템 콜을 커널 프로세스로 보내고 결과를 돌려주는 길. Linux 커널 호스트에서는 통과: 게스트 커널이 검사한 호출을 호스트 커널이 실행하고, 각 사실(fd 표, 메모리 지도, pid)의 주인은 하나다 | D2, D3, X-FR-2, X-FR-4 |
| `dsx/memory/` | 앱 메모리와 호스트로의 반환 | 게스트 프로세스의 메모리를 그 호스트 프로세스의 일반 메모리로 두고 격리 칸에 붙이는 일. fork의 COW에서 공유 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓴 페이지만 나누는 일. 고정 메모리, 상한, 부팅 예약, zram이 없고 압축은 호스트가 한다. 메모리 보고(private과 PSS, 익명과 파일) | D4, X-FR-3, X-FR-5, X-NFR-1, X-NFR-2 |
| `dsx/files/` | 파일과 호스트의 파일 캐시 | 게스트 커널의 파일 시스템이 호스트 파일 위에서 호스트의 캐시 하나를 쓰게 하는 일. 9p, virtiofs, SMB 같은 가상 파일 시스템을 거치지 않는다 | D4, D5, X-FR-6 |
| `dsx/hal/` | HAL 경계 뒤의 장치 | 소리, 카메라, 위치, 그래픽, 네트워크, USB, 입력, 배터리와 전원, 시간, 클립보드와 끌어 놓기, 프린터. 커널 프로세스가 호스트 API로 다른 호스트 프로그램처럼 쓴다. 게스트 앱이 열 때 호스트에서 열고 닫으면 놓는다. 가상 하드웨어, 통과 설정, 동의 단계가 없다. 그래픽은 Vulkan API 원격(Linux 커널 호스트에서는 GPU 장치를 직접), 네트워크는 호스트 소켓과 같은 IP | D5, X-FR-7, X-FR-8 |
| `dsx/window/` | 게스트 창마다 호스트 창 하나와 그 제목 표시줄 | 게스트 창마다 호스트 창 하나, 호스트 창 기능(스냅 레이아웃, 창 메뉴, 끌기, 가장자리 스냅, 작업 표시줄 미리 보기)의 연결, 게스트 바탕화면을 두 번째 화면으로 보여 주는 일 | D7, X-FR-9, X-FR-10 |

제목 표시줄을 다루는 방식은 제품마다 다르다(D7). DSX의 게스트는 게스트가 그린 창 모양을 두고 호스트의 기능을 옮겨 붙이며, DSA는 호스트 창의 제목 표시줄로 바꾼다. 어느 쪽을 쓰는지는 서브시스템이 고르는 정책이고, 창을 만들고 기능을 잇는 코드는 `dsx/window/` 하나다.

### 층 옆의 공용 코드

모든 층이 쓰는 코드는 층 폴더 옆, `dsx/` 바로 아래에 둔다.

- **프로토콜:** 게스트와 호스트가 주고받는 메시지의 정의는 하나이고, 코덱은 그 정의에서 생성한다. 손으로 쓰지 않는다. 연결마다 프로토콜 판과 스키마 해시를 확인한다.
- **설치와 사용자:** 시스템 경로에 한 벌 설치하고 데이터는 사용자마다 두는 규칙(D8, X-FR-11), 샌드박스 앱 이름 뒤의 ` (Sandbox)`(D10, X-FR-12).
- **서명:** 실행되는 모든 호스트 파일을 서명할 수 있게 지키는 규칙과, 로드하는 코드의 서명과 게시자 확인(D17, X-NFR-4).

## 3. 코어와 어댑터의 선

층 안에서 모든 호스트에 공통인 코드는 꾸밈 없는 이름의 파일이고, 이것이 코어다. 한 호스트나 호스트 묶음에만 해당하는 코드는 Kotlin Multiplatform의 소스 세트 이름을 붙인 파일이고, 이것이 어댑터다.

```
window.rs            모든 호스트
window.linux.rs      모든 Linux 호스트
window.linuxX64.rs   x86_64 Linux만
window.mingw.rs      Windows
window.macos.rs      macOS
```

- 쓰는 이름은 KMP의 기본 소스 세트 이름이다: `linux`, `linuxX64`, `linuxArm64`, `mingw`, `mingwX64`, `apple`, `macos`, `macosArm64`, `ios`, `android`, `native`, `jvm`, `wasmJs`. 그래서 같은 이름이 Rust와 Kotlin에서 같은 호스트를 뜻한다.
- Rust는 모듈에 `#[cfg]`와 `#[path]`를 붙여 파일을 고른다. Kotlin은 같은 규칙을 소스 세트로 쓴다.
- 꾸밈 없는 파일은 OS API를 부르지 않고, OS 핸들을 들지 않으며, 플랫폼으로 갈라지지 않는다. OS API는 이름을 붙인 파일에만 있다.
- OS 차이는 어댑터가 코어에 넘기는 데이터(상수, 표, 열거값)나 어댑터가 구현하는 trait 메서드로 나타낸다. 코어 안에 플랫폼으로 갈라지는 `if`나 `match`를 두지 않는다.
- OS와 무관한 동작(규칙, 상태 기계, 큐, 공식, 지역화 문장)은 코어에 한 번만 있다. 어댑터가 다른 어댑터도 필요한 것의 사본을 갖지 않는다. 같은 로직을 두세 번 쓰면 어긋나고, 고친 것이 한 호스트에만 닿기 때문이다.
- **게스트 사이의 차이는 접미어가 아니다.** Android, Linux, Windows, XNU 게스트마다 다른 것은 그 서브시스템의 폴더(`subsystems/<name>/`)에 둔다.

## 4. 서브시스템이 더하는 것

서브시스템은 `dsx/`에 기대고, 자기에게만 필요한 것을 `subsystems/<name>/`에 둔다. 코어에 있는 것의 사본을 따로 갖지 않는다.

| 폴더 | 저장소 | 코어 위에 더하는 것 | 근거 |
|---|---|---|---|
| `subsystems/dsa/` | DSA | Android 게스트에만 필요한 것. DSA 저장소에 있고 이 저장소에는 없다 | D16 |
| `subsystems/dsl/` | DSX | DSL 전용 Linux 커널의 `arch/`(배포판마다 커널 하나, 파일 시스템이 다른 DE끼리는 namespace), 배포판 설치와 추가(기본 Ubuntu Server, 추천 Zorin OS Core), systemd를 최소 대상만 올리는 시작, 게스트 안의 Wayland 합성기와 XWayland가 창 표면을 복사 없이 넘기는 일, 호스트와 합치기(`.desktop` 파일을 시작 메뉴로, 클립보드, IME, 소리), `dsl shell`과 Windows Terminal 프로필, WSL과 함께 설치, 쉴 때 도는 것 줄이기, CUDA 드라이버 API 원격(Windows)과 `/dev/nvidia*` 통과(Linux) | D11, L-FR-1 ~ L-FR-8, L-NFR-1, L-NFR-2 |
| `subsystems/dsw/` | DSX | Microsoft 배포 경로에서 받는 일, 최상위 창마다의 화면 트리를 넘기는 일과 DSW 에이전트(`SetWinEventHook`), HID 입력 드라이버와 TSF 텍스트 서비스, GPU 드라이버(WDDM 커널 모드 드라이버, Vulkan 원격, vkd3d-proton과 DXVK 바탕의 D3D), 장치 드라이버(Storport, 파일 시스템 리디렉터, NDIS, WaveRT, AVStream, ACPI 배터리, USB, 프린터), 메모리 반환 | D12, W-FR-1 ~ W-FR-10 |
| `subsystems/dsg/` | DSX | 진짜 XNU를 커널 프로세스로 두는 일(BSD 시스템 콜과 Mach 트랩 모두 XNU), 프레임워크(macOS 호스트는 Apple의 진짜, Windows와 Linux 호스트는 바이너리 수준에서 같게 다시 구현한 UIKit, SwiftUI, Core Animation, CoreGraphics, CoreText, AppKit, CoreAudio, AVFoundation, VideoToolbox, launchd), `indium`과 Iridium 바탕의 Metal, iOS 앱 실행. APSL 소스는 저장소에 넣지 않는다 | D14, G-FR-1 ~ G-FR-7 |

서브시스템의 장치 드라이버와 프레임워크는 그 게스트 OS 안의 자리(드라이버 자리, HAL 자리)에 들어가는 코드다. 그 아래에서 호스트 API를 부르는 일은 `dsx/hal/`이 맡는다(X-FR-7).

받아 와 패치하는 외부 소스의 패치는 `patches/<library>/`에, 이미지에 넣는 외부 앱과 그 설정은 `apps/`에 둔다. 라이선스가 다른 소스(XNU, `dyld` 같은 APSL 소스)는 저장소에 넣지 않고 고정된 판을 받아 와 패치한다(C3, G-FR-6).

## 5. 코드가 오는 길

- `dsx/`의 코드는 DSA 안에서 게스트 중립 부분(합성기, 창 규칙, 전원, 메모리, 디스크, 업데이트)을 떼어 DSA의 `dsx/`로 옮기는 방식으로 생긴다. 새로 따로 쓰지 않는다(D16).
- 두 저장소의 `dsx/`와 `AGENTS.md`는 Core sync가 맞춘다. 각 저장소의 "Core sync" 워크플로가 상대 저장소의 `develop`에서 지난 동기화 뒤 `dsx/`나 `AGENTS.md`를 건드린 커밋을 가져와 자기 저장소에 PR을 연다. 커밋은 작성자와 메시지를 유지하고 `Core-Sync-From: <dsa|dsx>@<commit>` 트레일러를 받는다. 이 트레일러가 있는 커밋은 되돌려 보내지 않는다.
- 두 저장소가 같은 줄을 바꿨으면 그 동기화 PR에서 이 저장소의 코어를 기준으로 푼다.
- 패키지 의존이나 git submodule은 쓰지 않는다. 두 저장소는 같은 파일을 각자 갖는다.
- 한 저장소에만 필요한 것은 `dsx/`에 두지 않고 그 저장소의 `subsystems/`에 둔다. `dsx/`를 일부러 두 저장소에서 다르게 고치지 않는다.
- 커널 프로세스와 격리 칸(D1, D2)은 Android 게스트와 Linux 게스트가 함께 쓰므로 `dsx/process/`, `dsx/syscall/`, `dsx/memory/`에 있다.
