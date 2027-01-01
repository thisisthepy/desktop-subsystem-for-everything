# RESEARCH

이 문서는 DSX의 결정을 내리기 위해 한 조사를 기록한다. 조사에 쓴 스크립트와 실험 폴더는 남기지 않고, 무엇을 확인했고 무엇을 결정했는지만 남긴다. 결정 자체는 INTENT에 있다.

처음 판의 항목은 모두 2026-12-06부터 12-13까지의 설계 논의에서 나왔다. 측정의 상당수는 DSA(Android 게스트)에서 했다. DSX의 게스트가 같은 구조를 쓰므로 근거로 함께 둔다.

## R1. VM 구조가 드는 메모리 (DSA)

질문: 게스트를 VM에 넣으면 메모리가 어디에 드는가.

방법: DSA 1.1.1-dev.91, 2026-12-13, 소유자 PC. FLO를 띄우기 전과 뒤의 호스트 private working set과 게스트 안의 분류를 쟀다. 띄우기 전 값은 부팅 4분 뒤라 안정되기 전이었다.

| 항목 | FLO 전 (MiB) | FLO 후 (MiB) |
|---|---|---|
| DSA 전체 (호스트 private working set) | 422 | 1,220 |
| VM 실제 RAM | 229 | 1,072 |
| 렌더러 + 창 관리자 + 서비스 + 앱 창 | 130 | 85 |
| 게스트 안: 파일 캐시 | 498 | 540 |
| 게스트 안: 커널(slab, 페이지 표, zram 저장소 등) | 453 | 340 |
| 게스트 안: 프로세스 anon | 53 | 244 |
| 게스트 안: 부팅 예약 | 62 | 62 |
| FLO (PSS) | | 162 |

결과:

- 쉬는 동안 호스트가 거둬 간 메모리가 앱 하나를 여는 순간 거의 통째로 다시 올라온다.
- 늘어난 몫 대부분은 VM이라서 생기는 커널과 파일 캐시다.
- 호스트 프로세스만으로 80–130 MiB라, 앱이 없을 때 100 MiB 미만은 VM 구조에서 닿을 수 없다.
- 2026-12-11 측정(쉬는 DSA): 실제 RAM 292 MiB, commit 1,015 MiB. 게스트 사용 약 570 MiB 중 프로세스 118, 파일 캐시 약 220, 게스트 커널과 예약 약 250 MiB. 대부분이 VM 안에 OS를 하나 더 둔 비용이다.

결정: 게스트를 VM에 넣지 않는다(INTENT C2, D1, D4).

## R2. 다른 프로젝트가 진짜로 쓰는 층

질문: 다른 OS의 앱을 돌리는 프로젝트가 어느 층을 진짜로 쓰고 어느 층을 흉내 내는가.

방법: 각 프로젝트의 저장소, 개발자의 글, 이슈를 읽었다(2026-12).

| | 커널 | C 라이브러리 | 런타임 | 프레임워크 | 시스템 서비스 | 샌드박스 |
|---|---|---|---|---|---|---|
| Mac.apk | 없음 | 흉내 | OpenJDK (ART 아님) | 흉내 | 흉내 | 없음 |
| droidsim (`apksim`) | 없음 | 확인 못 함 | 진짜 ART | 진짜 | 앱 안에서 흉내 | 확인 못 함 |
| Anside | 커널 호출만 흉내 | 진짜(조금 고침) | 진짜 | 진짜 | 진짜 | 없음 |
| Waydroid | 진짜(호스트와 공유) | 진짜 | 진짜 | 진짜 | 진짜 | 컨테이너 |
| DSA (VM) | 진짜(VM 안) | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + VM |
| 커널 프로세스 구조 | 진짜(프로세스) | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + 격리 칸 + AppContainer |

결과:

- Mac.apk: 79개 앱 중 57개 완전 동작. 실패는 대부분 다시 만든 프레임워크와 서비스에서 났다.
- Anside: Douyin을 켰을 때 전체 4.6 GB로 에뮬레이터(4.5 GB)와 비슷했다. CPU는 0.85코어 대 7코어.
- droidsim은 공식 문서가 없고, 개발자의 글과 GitHub 이슈만이 근거다. 앱 하나만 돌리는 개발 도구다.
- 흉내 내는 층이 많을수록 호환성이 떨어지고, 커널을 VM에 두면 메모리가 겹친다. 커널을 진짜로 두되 VM에 넣지 않는 자리가 비어 있다.

결정: INTENT C1, D1.

## R3. 진짜 NT 커널을 호스트 프로세스로 돌린 선례

질문: 진짜 `ntoskrnl.exe`를 호스트 프로세스로 돌린 공개 프로젝트가 있는가.

방법: 공개 논문과 프로젝트를 찾았다(2026-12-13).

결과: 없다. 가장 가까운 것은 둘이고, 둘 다 Microsoft 소스를 고쳐 만들었으며 공개되지 않았다.

| 선례 | 한 일 | DSW와 같은 점 |
|---|---|---|
| Drawbridge (Microsoft Research, 2011) | Windows 7을 라이브러리 OS로 만들어 앱마다 피코 프로세스에서 돌림. Office가 돈다. 그래픽은 RDP | 앱마다 호스트 프로세스 |
| Xen의 Windows XP 반가상화 (Cambridge, 2003–04) | XP의 HAL과 메모리 관리를 바꿈. 간단한 사용자 프로세스까지 도달 | NT의 하드웨어 층 교체 |

다시 구현한 쪽(ring3k, Neptune OS, Wine)은 참고만 한다.

확인한 장애물:

- Windows 10부터 HAL 대부분이 `ntoskrnl` 안에 합쳐져 있어, 하드웨어를 만지는 코드가 커널 곳곳에 있다.
- 진짜 `win32k.sys`를 완전한 커널 밖에서 돌린 선례는 없다.
- Windows 사용권은 역공학과, Windows의 기능을 따로 떼어 쓰거나 가상화하는 것과, 기술적 제한을 우회하는 것을 금지한다(2.c절).

결정: INTENT D12. 커널을 고치지 않는다(2026-12-26).

## R4. 커널을 프로세스로 돌리는 방식

질문: 진짜 커널을 VM 없이 호스트 프로그램으로 돌리는 방식 가운데 무엇을 따르는가.

방법: 2026-12-06부터 12-13까지 아래 방식을 검토했다.

| 방식 | 무엇인가 | 결론 |
|---|---|---|
| unkernel | 진짜 Linux v7.3에 `arch/wasm`을 새로 만들어 WebAssembly 모듈 하나로 빌드. fork, mmap, CoW, 시그널은 진짜 mm 코드. 사용자 공간은 aarch64 에뮬레이터 kwemu(초당 2.5–3억 명령). 커널이 `/init`까지 약 70 ms. GPL-2.0 | `arch/`만 바꾸면 진짜 커널이라는 선례. 사용자 공간을 에뮬레이터로 돌리는 부분은 느려서 받지 않는다 |
| UML (User Mode Linux) | 진짜 커널을 일반 프로세스로. 사용자 프로세스와 메모리를 커널 자신의 코드로 관리. Linux 호스트 전용 | 채택한 방식의 모델. 호스트별 `arch/`를 새로 만든다 |
| LKL (Linux Kernel Library) | 진짜 커널을 라이브러리로. `arch/lkl` | 사용자 프로세스를 다루지 않고, 사실상 CPU 하나로 돈다. 채택하지 않는다 |
| gVisor KVM 플랫폼 | 앱을 가상 CPU의 ring 3에 두고, 시스템 콜이 나면 VM exit로 호스트의 Sentry에 넘김 | Sentry는 Go로 다시 만든 커널이라 호환 레이어다. 앱을 가두는 틀만 참고한다 |
| LiteBox | Microsoft, MIT, Rust. VM도 커널도 없이 Linux 프로그램을 Windows 프로세스에서. 메모리는 `VirtualAlloc2`로 그 프로세스 것 | 호환 레이어라 제외(소유자 지적). fork와 binder가 없다. 앱 메모리를 호스트 프로세스 것으로 두는 방식만 참고한다 |
| Twoyi | Android 호스트에서 커널 인터페이스를 흉내 내고 그 위 Android는 진짜. 부팅 약 1초 | Windows로 옮기면 WSL1의 길이다 |
| xnulinux | XNU를 Linux 커널 모듈로 올림 | 진짜 커널을 다른 OS 위에 얹은 예. 8 GB 예약, 격리 없음 |
| Waydroid | LXC 컨테이너로 Android `/init` 실행, 호스트 커널 공유 | user namespace 분리 없음, 게스트 SELinux 안 돎. Linux 호스트에서 게스트 커널을 두는 이유(INTENT D3) |
| WHP로 VM 직접 만들기 | 커널 전체를 VM 안에 두고 메모리만 쓸 때 받기 | 게스트 커널 몫(약 250 MiB)이 그대로 남는다 |
| simbox / x86sim | iOS 시뮬레이터를 Linux에서 VM 없이(Darling + dynarmic + metal2vulkan). Mac VM은 QMP로 vCPU만 세워 316 ms에 재개 | 샌드박스가 없다. 가져올 것 없음. iOS 앱이 시뮬레이터 화면 없이 바로 도는 모습만 DSG의 창이 따른다 |

결정: INTENT D1. 직접 만드는 부분은 `arch/` 하나로 좁혀지고, 그 위는 모두 진짜다. 호스트별 `arch/`는 새로 만들어야 하고, 시험한 적은 없다.

## R5. fork를 어떻게 하는가

질문: 커널 프로세스 구조에서 fork의 copy-on-write를 누가 하는가.

방법: NT 커널의 프로세스 복제 기능과 커널 자신의 COW를 견줬다. NT 쪽 내용은 기억에 기댄 것이며 문서를 다시 확인하지 않았다.

결과:

- Win32 API에는 fork가 없지만 NT 커널에는 있다. WSL1의 `lxcore.sys`는 NT 메모리 관리자에게 주소 공간을 copy-on-write로 복제하게 해서 fork를 처리했다. 사용자 모드에서도 `RtlCloneUserProcess`, `NtCreateProcessEx`로 부를 수 있다.
- 후보 1: 호스트 프로세스를 NT의 복제 기능으로 COW 복제하고, 새 프로세스에 격리 칸을 새로 붙인다.
- 후보 2: 진짜 커널이 COW를 결정하고, `arch/`는 공유 메모리 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓰기가 일어난 페이지만 나눈다.

결정: 후보 2(INTENT D1). fork를 자주 하는 프로세스(Android의 zygote)가 있으므로, 격리 칸에 메모리를 붙이고 떼는 비용이 핵심 측정 대상이다(PROJECT).

## R6. (비움)

커널을 패치하려고 한 조사였다. 2026-12-26에 소유자가 커널 패치를 그만두기로 해 지웠다.

## R7. 시스템 콜 비용 (추정)

질문: 시스템 콜마다 격리 칸을 나갔다 오면 얼마가 드는가.

방법: 아직 재지 않았다. 아래는 2026-12-06의 추정이다.

- VM 구조: 커널이 VM 안에 있어 시스템 콜은 약 0.1 µs. VM exit는 장치 입출력에서만 생긴다.
- 커널 프로세스 구조: WHP의 exit 왕복은 수 µs로 본다. 시스템 콜마다 수십 배가 든다.
- Android의 binder 호출 한 번에 시스템 콜 2–4번과 스레드 전환 두 번이 들고, futex와 epoll이 따라붙는다. 화면이 움직이는 동안 binder 호출은 초당 수천에서 수만 번이다.
- 초당 시스템 콜 10만 번에 각 5 µs가 더 들면 전환에만 CPU 코어 절반이 쓰인다.

줄일 방법의 후보와 첫 측정은 PROJECT에 있다.

## R8. DSG가 가져다 쓰는 소스의 라이선스

질문: DSG가 가져다 쓸 소스는 Apache-2.0 저장소와 함께 배포할 수 있는가.

방법: 각 프로젝트의 라이선스 파일을 확인했다(2026-12-13).

| 층 | 가져올 것 | 라이선스 |
|---|---|---|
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
| SwiftUI 상태와 레이아웃 | OpenSwiftUI | MIT |
| AppKit 참고 | GNUstep 라이브러리 | LGPL |

DSW 쪽: DXVK는 zlib, vkd3d-proton은 LGPL-2.1이다.

결과:

- APSL 2.0은 파일 단위 카피레프트다. 고친 APSL 파일은 APSL로 남고, 배포하면 소스를 공개한다.
- Apple이 공개한 launchd와 CoreFoundation은 2021년 판에서 멈췄다.

결정: APSL 소스는 저장소에 넣지 않고 고정된 판을 받아 와 패치한다. LGPL 구성 요소는 별도 라이브러리로 두고 소스와 함께 배포한다(INTENT D12, D14).

## R9. Xcode와 Apple SDK 약관

질문: Apple 시뮬레이터나 SDK를 Apple이 아닌 하드웨어에서 쓸 수 있는가.

방법: Xcode와 Apple SDK 약관을 읽었다(2026-12-13).

결과: 2.5조와 2.7조가 Apple이 아닌 하드웨어에서 실행하거나 그렇게 하도록 돕는 것을 금지한다.

결정: DSG는 Apple 시뮬레이터를 쓰지 않는다. Windows와 Linux 호스트에서는 Apple 코드를 쓰지 않고 UIKit을 직접 만든다(INTENT D14).

## R10. 쉬는 게스트가 건드리는 메모리 (DSA)

질문: 호스트가 건드리지 않는 페이지를 내보낸다면, 앱이 없을 때 남는 메모리는 얼마인가.

방법: DSA 1.1.1-dev.91, 2026-12-13, 소유자 PC, VM 구조. 앱 창 없이 2분 뒤부터 10분 동안 건드린 양을 smaps로 쟀다. 영역마다 나눠 재고, 건드린 양은 영역 안 비율로 나눈 근사값이다. 측정 전에 쓰지 않는 메모리 약 375 MiB가 zram에 밀려나 있었다. 측정 도구가 약 3 MiB를 차지한다.

| 게스트 프로세스 전체 | 상주 | 10분 동안 건드림 |
|---|---|---|
| PSS (공유를 한 번만) | 84 MiB | 58 MiB |
| private | 59 MiB | 46 MiB |
| 익명 | 41 MiB | 32 MiB |

많이 건드린 것(건드린 PSS / private, MiB): `system_server` 20.5 / 16.9, `networkstack` 13.3 / 9.9, Play 서비스 6.5 / 4.5, `adbd` 4.3 / 4.3, DSA 에이전트 1.9 / 1.8.

같은 날 `Referenced`로 잰 별도 측정에서는(공유 페이지 중복 포함) `system_server` 89 MiB, `android.ext.services` 28, `networkstack` 19, Play 서비스 17, DSA 에이전트 11 MiB였다. 시스템 콜은 초당 113번, binder 트랜잭션은 초당 약 61번이었다.

결과: 앱이 없을 때 남는 것은 쉬는 게스트 프로세스가 실제로 건드리는 양에 커널 프로세스를 더한 값이다. 커널 값은 추정이다.

| 호스트 | 커널 (추정) | 합계 (추정) |
|---|---|---|
| Windows, macOS | 커널 프로세스 30–60 MiB | 약 75–110 MiB |
| Linux, Android | 통과로 줄어 20–40 MiB | 약 65–90 MiB |

지금 VM 커널은 회수 불가 slab 77, 페이지 표 28, vmalloc 41 MiB다. 남은 측정은 PROJECT에 있다.

## R11. WSL2에서 GPU 학습이 느려지는 곳

질문: WSL2에서 NVIDIA GPU로 학습할 때 어디서 느려지는가.

결과:

| 원인 | WSL2 | DSL |
|---|---|---|
| 데이터 읽기 | `/mnt/c`의 Windows 파일을 9p로 읽음. 데이터셋이 Windows 쪽에 있으면 가장 큰 병목 | 호스트 파일을 가상 파일 시스템 없이 읽고 쓴다 |
| 메모리 | VM 메모리 상한(기본 호스트의 절반), pinned 메모리와 unified memory 제약. 큰 배치나 데이터 로더 워커가 많을 때 걸림 | 고정 상한이 없다. 학습 프로세스의 메모리는 호스트 프로세스의 일반 메모리 |
| GPU 명령 경로 | CUDA, `/dev/dxg`, VMBus, Windows 드라이버. 작은 커널을 자주 부르는 작업에서 느려짐 | Windows는 CUDA 드라이버 API 원격, Linux는 통과 |

결정: INTENT D11.

## R12. 2026-12-05의 DSX 논의

2026-12-05 논의는 DSX의 목표(Parallels보다 나은 경험, 게스트는 진짜 OS, Wine은 경쟁 상대, 코어는 DSX에)를 정했다. 그때의 호스트와 게스트 표는 Windows 게스트에 VM이 남는다고 보고 같은 OS 조합과 macOS 게스트를 뺐다. 이 판단은 2026-12-13 결정으로 바뀌었다. Windows 게스트는 진짜 커널을 VM 없이 돌리고(INTENT D12), 같은 OS 조합은 샌드박스로 두며(D10, D13), XNU 게스트는 DSG가 된다(D14). 지금의 호스트 목록은 INTENT D9에 있다.

R13부터 R29까지는 2026-12-13 소유자와 합의한 설계 문서 "DSA/DSX 새 구조: 커널 exe와 앱별 격리 칸"(Dec 13, 2026 · @Chaeun Mun)를 줄이지 않고 절마다 옮긴 것이다.

## R13. 목표와 조건

VM을 없애고, 진짜 Linux 커널을 Windows 프로그램(`dsa-kernel.exe`)으로 돌리며, Android 프로세스는 각각 Windows 프로세스로 만든다. 세 조건을 동시에 만족하는 것이 목표다.

1. **호환성:** x86과 arm64 번역 문제를 빼고 100%에 가깝게. 커널, bionic, ART, 프레임워크, 시스템 서비스는 진짜를 쓴다.
2. **메모리:** 앱이 없을 때 Windows에서 실제 RAM 100 MiB 미만. 앱이 있을 때는 Android에서 그 앱이 실제로 쓰는 만큼만. 호스트와 겹치는 자원(파일 캐시, 압축, 고정 메모리)은 쓰지 않는다.
3. **샌드박스:** SELinux, 앱별 uid, seccomp를 그대로 유지하고, Windows와의 경계를 더한다.

조건: Android는 멈추지 않는다(쉬는 상태는 Doze). 스냅숏은 쓰지 않는다. 이 구조는 DSA 저장소 INTENT_legacy의 D1(전용 VM)을 바꾸며, DSX 저장소를 따로 만드는 일과 함께 결정한다.

## R14. 지금 구조(VM)의 측정값

FLO 하나를 띄우면 FLO 자체는 162 MiB인데 DSA 전체는 1,220 MiB가 된다. 늘어난 몫 대부분은 VM이라서 생기는 커널과 파일 캐시다. 측정: 1.1.1-dev.91, 2026-12-13, 소유자 PC. 띄우기 전 값은 부팅 4분 뒤라 안정되기 전이었다.

| 항목 | FLO 전 (MiB) | FLO 후 (MiB) |
| --- | --- | --- |
| DSA 전체 (호스트 private working set) | 422 | 1,220 |
| VM 실제 RAM | 229 | 1,072 |
| 렌더러 + 창 관리자 + 서비스 + 앱 창 | 130 | 85 |
| Android 안: 파일 캐시 | 498 | 540 |
| Android 안: 커널(slab, 페이지 표, zram 저장소 등) | 453 | 340 |
| Android 안: 프로세스 anon | 53 | 244 |
| Android 안: 부팅 예약 | 62 | 62 |
| FLO (PSS) |  | 162 |

- 쉬는 동안 Windows가 거둬 간 메모리가 앱 하나를 여는 순간 거의 통째로 다시 올라온다.
- 앱이 없어도 백그라운드 앱(Spotify 366 MiB)과 Play 서비스 프로세스 6개가 남아 있었다.
- 호스트 프로세스만으로 80~130 MiB라, 앱이 없을 때 100 MiB 미만은 VM 구조에서는 닿을 수 없다.

## R15. 다른 프로젝트가 진짜로 쓰는 층

흉내 내는 층이 많을수록 호환성이 떨어지고, 커널을 VM에 두면 메모리가 겹친다. 이 구조는 커널을 진짜로 두되 VM에 넣지 않는 다섯 번째 자리다.

|  | 커널 | bionic | 런타임 | 프레임워크 | 시스템 서비스 | 샌드박스 |
| --- | --- | --- | --- | --- | --- | --- |
| [Mac.apk](https://github.com/kksimp/Mac.apk) | 없음 | 흉내 | OpenJDK (ART 아님) | 흉내 | 흉내 | 없음 |
| droidsim (Android CLI `apksim`) | 없음 | 확인 못 함 | 진짜 ART | 진짜 | 앱 안에서 흉내 | 확인 못 함 |
| [Anside](https://github.com/Simpleyyt/Anside) | 커널 호출만 흉내 | 진짜(조금 고침) | 진짜 | 진짜 | 진짜 | 없음 |
| Waydroid | 진짜(호스트와 공유) | 진짜 | 진짜 | 진짜 | 진짜 | 컨테이너 |
| 지금 DSA | 진짜(VM 안) | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + VM |
| **새 구조** | **진짜(exe)** | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + 격리 칸 + AppContainer |

- Mac.apk: 79개 앱 중 57개 완전 동작. 실패는 대부분 다시 만든 프레임워크와 서비스에서 났다.
- Anside: Douyin을 켰을 때 전체 4.6 GB로 에뮬레이터(4.5 GB)와 비슷했다. CPU는 0.85코어 대 7코어.
- droidsim은 공식 문서가 없고, 개발자의 글과 GitHub 이슈만이 근거다. 앱 하나만 돌리는 개발 도구다.

## R16. 구조 개요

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

호스트: Windows, macOS, Linux, Android. 자세한 내용은 아래 DSL 절.

| 층 | 구조 |
| --- | --- |
| 커널 | 진짜 Linux 커널, DSA와 따로 쓴다. Windows와 macOS에서는 DSA와 같은 커널 프로세스 구조. Linux와 Android 호스트에서는 게스트 커널 + 통과 |
| 사용자 영역 | 배포판의 사용자 영역을 그대로 쓴다. 배포판 이미지에는 커널이 없다. 기본은 모든 호스트에서 Ubuntu Server. Windows, macOS, Linux 호스트의 배포판 추가 목록에서 Zorin OS(Core)를 추천하고, 다른 배포판도 추가할 수 있으며, 기본 배포판도 지울 수 있다 |
| 시스템 콜 전달 | DSA와 같다 |
| 앱 메모리 | DSA와 같다. VM 메모리 상한이 없다 |
| 파일 | 호스트 파일을 가상 파일 시스템(9p) 없이 읽고 쓴다 |
| 그래픽 | DSA와 같은 Vulkan 원격, OpenGL은 그 위 |
| GPU 연산 (CUDA) | Windows: CUDA 드라이버 API 원격(`libcuda.so`를 DSL의 것으로 바꾸고 호스트의 `nvcuda.dll`을 부른다). dxg는 쓰지 않는다. Linux: `/dev/nvidia*` 통과. macOS: CUDA 없음 |
| 창 | 게스트의 창 모양을 그대로 두고 호스트의 창 기능을 옮겨 붙인다 |
| 터미널 | Windows Terminal에 등록한다 |

### DSG (XNU 게스트, 내부 이름 Galápagos)

호스트: Windows, macOS, Linux. iOS 앱도 DSG로 돈다.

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

호스트: Windows, macOS, Linux.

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

**Windows 호스트 (DSW 샌드박스):** 호스트 커널을 함께 쓰므로 진짜 GPU 드라이버를 그대로 쓴다.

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

**Windows 호스트 (DSW 샌드박스):** 호스트 커널과 드라이버를 그대로 쓴다.

#### DSW 샌드박스의 격리 (Windows 호스트)

(이 절의 안은 쓰지 않는다. Windows 호스트의 DSW도 자기 NT 커널을 둔다. INTENT D12, 2026-12-26.)

- 호스트 커널을 함께 쓴다. VM과 Windows Sandbox는 쓰지 않는다.
- **격리 수단:** AppContainer(더 좁게는 LPAC)와 작업 개체. 호스트 파일, 레지스트리, 다른 프로세스, 네트워크, 장치(카메라, 마이크, USB)는 권한 단위로 막고 허락한 것만 열어 준다.
- **설치 위치:** 앱이 설치하며 쓰는 파일과 레지스트리는 앱마다의 가상 파일 시스템과 가상 레지스트리에 모은다. 앱을 지우면 흔적이 남지 않는다.
- **Windows 판:** 호스트 Windows를 그대로 쓴다. Windows 판을 DSW가 통제하는 원칙은 DSW 샌드박스에는 적용하지 않는다.
- **창, GPU, 장치:** 호스트 것을 그대로 쓰되, 격리가 허락한 범위 안에서만 쓴다.

* **샌드박스에서 돌 수 없는 앱:** 커널 드라이버나 관리자 권한이 꼭 필요한 앱(일부 안티치트, VPN 클라이언트)은 샌드박스에서 실행할 수 없다고 알리고, 같은 앱을 DSW(진짜 커널)에서 열도록 권한다.

## R17. 커널: UML 방식의 Windows `arch/`

커널 소스에서 `arch/` 하나만 새로 만들고 나머지(VFS, binder, SELinux, 네트워크, 스케줄러, 메모리 관리)는 진짜를 그대로 쓴다. 보통의 x86 커널은 CPU를 직접 쥐어야(최고 권한 모드, 페이지 표, 인터럽트) 돌기 때문에, exe로 돌려면 이 부분을 바꿔야 한다.

| 후보 | 사용자 프로세스와 메모리 | 판단 |
| --- | --- | --- |
| LKL | 다루지 않음. `mmap`, `fork`를 커널 밖에서 따로 만들어야 함 | 맞지 않음. 호환성 위험이 커널 밖에 생김 |
| UML | 커널 자신의 코드가 처리. Linux 호스트 전용 | 방식을 따름 |
| **새 Windows `arch/`** | 커널이 결정하고, `arch/`는 페이지 표 대신 WHP 격리 칸에 메모리를 붙이는 호출로 바꿈 | 채택 |

직접 만드는 부분은 `arch/` 하나로 좁혀지고, 그 위는 모두 진짜다. UML이 이 방식으로 일반 배포판을 통째로 돌린다는 것이 근거다. Windows판은 새로 만들어야 하고, 시험한 적은 없다.

### fork

Win32 API에는 fork가 없지만 NT 커널에는 있다. WSL1의 `lxcore.sys`는 NT 메모리 관리자에게 주소 공간을 copy-on-write로 복제하게 해서 fork를 처리했다. 사용자 모드에서도 `RtlCloneUserProcess`, `NtCreateProcessEx`로 부를 수 있다. (기억에 기대른 내용이며 문서를 다시 확인하지 않았다.)

1. **Windows 프로세스를 COW로 복제:** NT의 복제 기능을 쓰고, 새 프로세스에 격리 칸을 새로 붙인다.
2. **커널이 직접 COW (채택):** 진짜 커널이 COW를 결정하고, `arch/`는 공유 메모리 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓰기가 일어난 페이지만 나눈다.

zygote는 fork를 자주 하므로, 격리 칸에 메모리를 붙이고 떼는 비용이 충분히 빠른지가 핵심 질문이다.

## R18. 샌드박스

Android의 샌드박스는 진짜 커널이 그대로 하고, Windows와의 경계는 Windows가 더한다. 모든 시스템 콜이 진짜 커널을 지나므로 SELinux가 빠짐없이 검사한다.

| 경계 | 누가 | 무엇을 막나 |
| --- | --- | --- |
| 앱 ↔ 앱, 앱 ↔ 시스템 | SELinux, 앱별 uid, seccomp (진짜 커널) | 지금 Android와 같음 |
| 앱 ↔ Windows | WHP 격리 칸 | 앱 코드는 칸 안에서만 돌고, 붙여 준 메모리만 보며, Windows API를 부를 수 없음 |
| 커널 exe ↔ Windows | AppContainer 같은 낮은 권한 | 커널에 결함이 있어도 그 exe의 권한 밖으로 못 나감 |

VM과 다른 점: 지금은 커널을 뚫어도 VM 안에 갇히지만, 이 구조에서는 커널 exe의 Windows 권한까지 간다. 커널 exe의 권한을 얼마나 좁게 묶느냐가 VM 경계를 대신한다.

## R19. 메모리

모든 페이지가 Windows가 아는 프로세스나 파일 캐시에 속하므로, Windows가 다른 프로그램과 똑같이 관리한다. VM일 때는 Windows가 VM 메모리를 하나의 덩어리로만 봐서 무엇이 쉬는 메모리인지 몰랐다.

| VM에서 드는 몫 | 새 구조 |
| --- | --- |
| 고정 VM 메모리, 추가 메모리용 장부(48), 부팅 예약(62) | 없음 |
| zram 저장소(94~184) | 없음. 압축은 Windows가 함 |
| 파일 캐시(498~540) | Windows 파일 캐시 하나로 |
| 커널 자료(slab, 페이지 표 등) | 커널 exe의 메모리. 쓰지 않는 부분은 Windows가 줄임 |
| 쉬는 프로세스 | Windows가 쉬는 프로그램처럼 줄임. 작업 관리자에 앱별로 보임 |

앱이 없을 때 남는 것은 커널 exe의 자료와 시스템 서비스 중 지금 깨어 있는 부분뿐이다. 동시에 따로 해야 할 일: 창이 없으면 렌더러와 창 관리자를 끝내고, 창 없는 앱 프로세스(Spotify 같은)를 정리하며, Play 서비스는 필요할 때만 뜨게 한다. 이 수치는 아직 재 본 적이 없다.

## R20. 위험과 첫 시험

가장 큰 위험은 Windows `arch/`의 메모리 관리가 진짜 커널의 기대를 정확히, 빠르게 따르느냐다. 여기서 막히면 구조 전체가 막히므로 이것부터 시험한다.

1. zygote의 fork: 격리 칸에 메모리를 붙이고 떼는 비용과 COW 정확성
2. binder의 메모리 매핑
3. 시그널, `futex`, `ptrace`
4. 커널 파일 시스템이 Windows 캐시를 쓸 때 `/data`의 쓰기와 일관성
5. 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM

열린 질문

- x86 PC에서 arm64 앱의 네이티브 코드 번역은 이 구조에서도 따로 필요하다.
- DSX 저장소와 나눌 경계: 커널 exe와 격리 칸은 Linux 게스트에도 그대로 쓰일 수 있다.

## R21. 검토한 다른 방식

2026-12-06부터 12-13까지 논의한 방식과 그 결론이다. 새 구조의 근거가 된 것은 unkernel(진짜 커널에 `arch/`만 새로)과 UML(커널이 사용자 프로세스를 직접 관리)이다.

| 방식 | 무엇인가 | 결론 |
| --- | --- | --- |
| [unkernel](https://github.com/pithings/unkernel) | 진짜 Linux v7.3에 `arch/wasm`을 새로 만들어 WebAssembly 모듈 하나로 빌드. fork, mmap, CoW, 시그널은 진짜 mm 코드. 사용자 공간은 aarch64 에뮬레이터 kwemu(초당 2.5~3억 명령). 커널이 `/init`까지 약 70 ms. GPL-2.0 | `arch/`만 바꾸면 진짜 커널이라는 선례. 사용자 공간을 에뮬레이터로 돌리는 부분은 느려서 받지 않음. WASM 호스트 후보로는 DSA 저장소 RESEARCH R76에 기록 |
| UML (User Mode Linux) | 진짜 커널을 일반 프로세스로. 사용자 프로세스와 메모리를 커널 자신의 코드로 관리. Linux 호스트 전용 | **채택한 방식의 모델.** Windows판 `arch/`를 새로 만듦 |
| LKL (Linux Kernel Library) | 진짜 커널을 라이브러리로. `arch/lkl` | 사용자 프로세스를 다루지 않고, 사실상 CPU 하나로 돔. 채택 안 함 |
| gVisor KVM 플랫폼 | 앱을 가상 CPU의 ring 3에 두고, 시스템 콜이 나면 VM exit로 호스트의 Sentry에 넘김 | Sentry는 Go로 다시 만든 커널이라 호환 레이어. **앱 가두는 틀만 참고** |
| [LiteBox](https://github.com/microsoft/litebox) | Microsoft, MIT, Rust. VM도 커널도 없이 Linux 프로그램을 Windows 프로세스에서. 메모리는 `VirtualAlloc2`로 그 프로세스 것 | 호환 레이어라 제외(소유자 지적). fork와 binder 없음. **앱 메모리를 Windows 프로세스 것으로 두는 방식만 참고** |
| Twoyi | Android 호스트에서 커널 인터페이스를 흉내 내고 그 위 Android는 진짜. 부팅 약 1초 | Windows로 옮기면 WSL1의 길. DSA 저장소 RESEARCH R75에 기록 |
| [xnulinux](https://github.com/AFK-surf/xnulinux) | macOS 커널(XNU)을 Linux 커널 모듈로 올림 | 진짜 커널을 다른 OS 위에 얹은 예. 8 GB 예약, 격리 없음. Windows에서는 커널 보호에 막힐 것으로 봄(확인 전) |
| Waydroid (Linux 호스트 커널 공유) | LXC 컨테이너로 Android `/init` 실행 | user namespace 분리 없음, Android SELinux 안 돎, 호스트 커널 공유. Linux 호스트가 VM을 택한 이유 |
| WHP로 VM을 직접 만들기 (12-11 제안) | 커널 전체를 VM 안에 두고 메모리만 쓸 때 받기 | 게스트 커널 몫(약 250 MiB)이 그대로라 앱이 없을 때 100 MiB 미만 목표에 못 미침 |
| 시스템 이미지 DAX (DSA 저장소 RESEARCH R39) | `system.vhdx`를 VirtualPMem으로 붙여 호스트 파일 캐시를 같이 씀 | 구현돼 있으나 기본 꺼짐(`direct_mapped_images`), PC에서 재지 않음. dm-verity와 함께 못 씀, 페이지 구조 37.8 MiB(DSA 저장소 RESEARCH R61), DSA 저장소 PROJECT Q12 |
| 부팅 뒤 스냅숏 | 부팅된 상태를 저장했다 되살림 | 소유자 거부. 항상 켜져 있는 Android가 목표(DSA 저장소 INTENT_legacy D33, D7) |
| Android 멈추기 (12-13 제안) | 앱이 없을 때 vCPU를 세우고 메모리를 Windows에 넘김 | 소유자 거부. Android는 멈추지 않음 |
| Wine | Windows 앱을 Linux에서 | DSX의 경쟁 상대. 게스트가 아님 |
| simbox / x86sim | iOS 시뮬레이터를 Linux에서 VM 없이(Darling + dynarmic + metal2vulkan). Mac VM은 QMP로 vCPU만 세워 316 ms에 재개 | 샌드박스 없음. 가져올 것 없음 |

## R22. 터미널

WSL처럼 DSA(Android)와 DSL(DSX의 Linux 게스트)도 Windows Terminal의 프로필로 등록해, 새 탭에서 바로 게스트 셸을 연다. 터미널은 adb를 거치지 않고 제어 채널을 쓴다(D3).

### Windows Terminal 등록

- WSL은 Terminal에 들어 있는 동적 프로필 생성기로 등록된다. 제3자 프로그램은 **JSON 프래그먼트 확장**으로 등록한다. 설치 프로그램이 모든 사용자용은 `%ProgramData%\Microsoft\Windows Terminal\Fragments\DSA`, 사용자별은 `%LOCALAPPDATA%\Microsoft\Windows Terminal\Fragments\DSA`에 JSON 파일을 둔다. (경로는 기억에 기대른 것이며 문서를 다시 확인해야 한다.)
- 프로필 내용: 이름(상표 규칙에 맞게, 예: "Android (DSA)"), 아이콘, 명령 `dsa shell`, 시작 폴더.
- 설치할 때 넣고 제거할 때 지운다. Android 버전이나 DSL 배포판이 여럿이면 프로필도 여럿이 된다.

### `dsa shell` (DSL은 `dsl shell`)

| 기능 | 방법 |
| --- | --- |
| 대화형 셸 | 게스트에 pty를 열고 제어 채널로 입출력을 잇는다. Android는 `shell` uid로 열고, root는 `su`의 소유자 승인을 거친다 |
| 창 크기 | Terminal 창이 바뀌는 이벤트를 받아 게스트 pty에 전달(`TIOCSWINSZ`) |
| Ctrl+C 등 | 제어 문자를 그대로 보내 게스트의 시그널이 되게 함 |
| 명령 하나 실행 | `dsa shell -- <명령>`. 표준 입출력과 종료 코드를 그대로 돌려 Windows 파이프라인에서 쓸 수 있음 |
| 파일 경로 | Windows 경로와 게스트 경로를 바꾸는 규칙(WSL의 `wslpath`에 해당) |
| 없을 때 시작 | 게스트가 쉬고 있으면 깨우고 연다 |

### 새 구조에서

셸은 Android(또는 Linux) 프로세스 하나이므로 새 구조에서는 격리 칸에서 도는 Windows 프로세스가 된다. pty는 커널 exe가 만들고, `dsa shell`은 그 pty에 붙는다. 터미널 규칙과 프로필 내용은 코어에 두고, Windows Terminal 프래그먼트와 macOS의 터미널 프로필처럼 OS에 붙는 부분만 플랫폼에 둔다. 이 기능은 SPEC에 아직 요구사항이 없다.

## R23. 배포 서명

서명은 배포 직전에 붙이는 단계가 아니라, **코드를 쓰는 단계부터 설계 조건으로** 다룬다. 새 구조는 프로세스와 실행 파일이 많아지고, 서명하지 않은 파일은 Windows의 Smart App Control, SmartScreen, Defender, 기업의 WDAC가 막거나 경고한다. 나중에 서명을 더하면 구조를 다시 고쳐야 하는 경우가 생긴다.

### 코드를 쓸 때 지킬 규칙

1. **실행되는 모든 Windows 파일은 서명할 수 있어야 한다.** `dsa-kernel.exe`, 격리 칸을 띄우는 프로세스, `dsa.exe`, 서비스, 렌더러, 설치 프로그램, DLL까지. 실행 중에 exe나 DLL을 만들어 디스크에 쓰고 실행하는 설계는 하지 않는다.
2. **서명된 파일을 설치 후에 고치지 않는다.** 설정이나 데이터는 따로 둔다. 실행 파일에 값을 써 넣으면 서명이 깨진다.
3. **로드하는 코드는 서명을 확인한다.** 플러그인, 번역 라이브러리, 업데이트로 받은 파일은 서명과 게시자를 확인한 뒤에만 씁다.
4. **번역기와 JIT:** 메모리 안에서만 만드는 코드는 괜찮다. 다만 격리 칸 밖의 Windows 프로세스에서 만드는 것은 정책(ACG 등)에 막힐 수 있으므로, 가능하면 격리 칸 안에 둔다.
5. **권한과 서명을 함께 설계한다.** AppContainer로 도는 커널 exe, 서비스의 허용 목록, 방화벽 규칙은 서명된 경로와 게시자에 묶는다.
6. **키는 저장소에 두지 않는다.** CI 비밀값이나 서명 서비스에 두고, 개발 빌드는 테스트 키로 서명해 서명 경로가 늘 실행되게 한다.
7. **서명된 결과로 시험한다.** CI 시험은 서명한 파일을 Smart App Control과 같은 정책이 켜진 환경에서 돌려, 서명 때문에 막히는 것을 미리 찾는다.

### 서명할 대상

| 대상 | 서명 |
| --- | --- |
| Windows 실행 파일, DLL, 설치 프로그램 | Authenticode (타임스탬프 포함) |
| Windows Terminal 프래그먼트, 설정 파일 | 설치 프로그램의 서명으로 함께 보호 |
| Android 이미지 | 플랫폼 키, verified boot(AVB), 이미지 목록의 서명(`image.json.sig`, 지금도 있음) |
| DSA 에이전트 등 시스템 앱 | 플랫폼 키로 APK 서명 |
| 커널 exe | Authenticode. GPL 코드여도 서명에는 문제가 없고, 소스 공개 의무를 따로 지킨다 |
| macOS | Developer ID 서명, 공증(notarization), 하이퍼바이저 entitlement |
| Linux 패키지 | 패키지 저장소의 GPG 서명 |

코드 서명 요구사항(DSA 저장소 SPEC FR-37, 이 저장소 SPEC X-NFR-4)은 아직 Draft이고, 어떤 인증서를 쓸지는 소유자가 정한다. 이 섹션은 그 결정과 상관없이 코드가 서명 가능한 모양을 지키게 하는 규칙이다.

## R24. DSA와 DSX, 게스트별 호스트

### DSA와 DSX의 차이

|  | DSA | DSX |
| --- | --- | --- |
| 앱 런처 | 없다. 앱은 호스트의 시작 메뉴와 작업 표시줄에서 연다 | 원하면 게스트의 바탕화면을 띄운다 |
| 화면 | 앱마다 호스트 창 하나 | 앱 창으로도, 각 운영체제의 두 번째 화면(모니터처럼)으로도 동작한다 |
| 제목 표시줄 | 호스트 창의 제목 표시줄로 바꾼다 | 게스트의 창 모양(제목 표시줄, 창 단추)을 그대로 둔다. 대신 호스트의 창 기능을 모두 옮겨 붙인다. 예: Windows에서 최대화 단추에 마우스를 올리면 나오는 스냅 레이아웃, 창 메뉴, 가장자리 스냅, 작업 표시줄 미리 보기 |

**iOS 앱 (DSG):** iOS 앱은 macOS 사용자 영역을 통해 실행되지만, 시뮬레이터 화면을 띄우지 않고 x86sim처럼 앱이 바로 돈다. 앱의 제목 표시줄은 DSA가 호스트 창에 통합하듯 macOS 창 디자인에 통합한다. 호스트마다 다르게 하지 않고, 모든 호스트에서 macOS 창 디자인을 쓴다.

### 게스트별로 지원하는 호스트

| 게스트 | 이름 | 호스트 |
| --- | --- | --- |
| Android | DSA | Windows, macOS, Linux, Android, WASM |
| Windows | DSW (풀네임 없음, 내부 이름 Windmill) | Windows, macOS, Linux |
| Linux | DSL | Windows, macOS, Linux, Android |
| XNU (Darwin 커널 기반) | DSG (풀네임 없음, 내부 이름 Galápagos) | Windows, macOS, Linux |

DSW와 DSG는 약칭만 쓰고 풀네임을 두지 않는다. "Windows"는 Microsoft 상표라 제품 이름에 넣을 수 없고, "Darwin"은 소프트웨어 분야에 다른 회사의 등록 상표가 많기 때문이다. 설명 문장에서는 "runs apps built for Microsoft Windows"처럼 호환을 밝히고 상표 각주를 단다. 로고는 제품마다 따로 만든다.

**우선순위:** DSX의 게스트 가운데 DSG가 가장 나중이다.

**내부 이름의 뜻:**

- **Windmill (DSW):** 영어로 풍차. Wind로 시작해 읽으면 Windows가 떠오르지만, 원래 있는 영어 단어라 Microsoft 상표를 비튼 이름이 아니다. 풍차의 날개는 창틀처럼 생겼고 돌아간다. 창(Windows)이 돌아간다, 곧 Windows 앱이 다른 운영체제 위에서 돌아간다는 그림이다.
- **Galápagos (DSG):** macOS의 커널 쪽 이름 Darwin은 찰스 다윈에서 왔다. Galápagos는 다윈이 진화를 관찰한 섬들이다. Apple이 쓴 이름을 가져오지 않고 Darwin에서 이어지게 골랐다. 따로 떨어진 섬처럼, 앱이 격리된 칸에서 돈다는 구조와도 뜻이 맞는다.

**같은 OS 호스트용 이름:** 게스트와 호스트가 같은 OS일 때의 제품은 "샌드박스"를 붙여 부른다.

| 게스트 = 호스트 | 이름 |
| --- | --- |
| Android 위 Android | DSA 샌드박스 |
| Linux 위 Linux | DSL 샌드박스 |
| macOS 위 macOS (XNU) | DSG 샌드박스 |
| Windows 위 Windows | DSW 샌드박스 |

**샌드박스 앱의 이름:** 샌드박스(DSA, DSL, DSG, DSW 샌드박스)에서 도는 앱은 호스트에 등록될 때 앱 이름 뒤에 `  (Sandbox) `를 붙인다. 예: `Notepad (Sandbox)`. 시작 메뉴, 작업 표시줄, 창 제목, 작업 관리자, 앱 목록 등 이름이 보이는 모든 곳에 같다. 호스트에 같은 앱이 설치되어 있어도 사용자가 둘을 구별할 수 있게 하기 위해서다.

iOS 앱은 XNU 게스트를 통해 간접적으로 지원한다.

## R25. Linux 커널 호스트의 통과(passthrough)

호스트 커널이 Linux인 경우(Linux 호스트, Android 호스트)에는 게스트 커널을 두되, 게스트 커널의 판단이 필요 없는 시스템 콜은 호스트 커널로 바로 보낸다. 호스트 커널만 쓰는 방식은 쓰지 않는다.

- **게스트 커널이 처리:** binder, 파일 열기와 만들기(SELinux 검사), 프로세스 생성, uid와 권한, 동작을 바꾸는 설정.
- **호스트 커널로 통과:** 게스트 커널이 이미 허용한 것을 쓰는 호출. 연 파일과 소켓의 읽기·쓰기, `futex`, 시간, 메모리 할당의 일부.
- **규칙:** 검사는 게스트 커널, 실행은 호스트 커널. 두 커널이 같은 사실(fd 표, 메모리 지도, pid)을 따로 들고 어긋나지 않게, 각 사실의 주인을 하나로 정한다. Android의 SELinux 검사를 건너뛰는 통과는 두지 않는다.
- **적용 대상:** Linux 위 Android, Android 안 Android. 통과되는 호출의 목록은 측정으로 정한다.

### 장치와 자원의 통과

시스템 콜과 같은 원칙(검사는 Android 커널, 실행은 호스트)을 장치와 자원에도 적용한다.

| 항목 | Linux 위 Android | Android 안 Android |
| --- | --- | --- |
| GPU | 호스트의 `/dev/dri` 렌더 노드를 직접 쓴다. Vulkan 원격 전달을 거치지 않는다 | 호스트 기기의 GPU 드라이버를 직접 쓴다 |
| 화면 합성 | Wayland 표면에 dmabuf로 복사 없이 넘긴다 | `HardwareBuffer`와 `SurfaceControl`로 호스트 합성기에 복사 없이 넘긴다 |
| 파일 | 열 때 Android 커널이 SELinux로 검사하고, 읽기·쓰기는 호스트 파일 시스템에서 한다. 페이지 캐시는 하나다 | 같다 |
| 네트워크 | 가상 NIC 없이 호스트 소켓을 쓴다 | 같다 |
| 오디오, 카메라, 센서 | PipeWire, V4L2, IIO로 보낸다 | 호스트 Android의 서비스로 보낸다 |
| 메모리 회수 | 호스트의 cgroup과 메모리 압박 신호를 따른다. zram을 따로 두지 않는다 | 호스트의 lmkd가 안쪽 프로세스까지 본다 |
| ART 파일 | 해당 없음 | 호스트와 Android 버전이 같으면 boot image를 함께 쓴다 |

두 경우 모두 자주 쓰는 경로(GPU, 파일 읽기·쓰기, 네트워크)를 통과 쪽에 둔다. Android 안 Android에서 가로채는 호출은 비용이 크기 때문이다.

### Waydroid와 비교 (Linux 위 Android)

Waydroid 소스, 문서, 이슈에서 확인한 것이다(2026-12-13). "추론"은 설정에서 얻은 결론이다.

| 항목 | Waydroid | DSA 새 구조 |
| --- | --- | --- |
| 메모리 | 예약이나 상한 없음(LXC 설정) | 같음. 게스트 커널만큼 더 듦 |
| 커널 | 호스트 커널에 binder와 PSI가 필요(`drivers.py`, 문서). Fedora 43, Raspberry Pi 5, WSL2에서 시작 실패 보고 | Android 커널을 가져감. 호스트에 binder가 필요 없음 |
| SELinux | 컨테이너 안에서 꺼짐(이슈 #2433, #1179) | Android 정책 그대로 |
| 격리 | uid 매핑 없이 `sys_admin`, `sys_ptrace` 등을 유지, AppArmor 기본 `unconfined`(`config_3`). 특권 컨테이너(추론) | 게스트 커널이 검사. 격리 칸 또는 seccomp |
| 쉴 때 | 앱이 없으면 컨테이너를 얼림(`persist.waydroid.suspend`, 기본 켜짐) | 멈추지 않음. 알람, 푸시, 동기화 유지 |
| GPU | 호스트 `/dev/dri` + Mesa. NVIDIA는 제외되어 SwiftShader(`gpu.py`) | 호스트 `/dev/dri`, NVIDIA 포함 |
| 화면 | Wayland 필수, 앱별 창은 속성으로 켬 | X11과 Wayland, 앱별 창이 기본 |
| Android | 문서상 기본 13, 1.6.3부터 16 이미지 초기 지원 | 지원하는 최신 버전 |
| ARM 번역, Play | 제3자 스크립트 | DSA가 직접 지원 |
| 에이전트, 터미널 | 없음 | 접근성, 스크린샷, 입력 경로, `dsa shell` |

출처: github.com/waydroid/waydroid(`data/configs/config_*`, `tools/helpers/lxc.py`, `drivers.py`, `gpu.py`, `tools/actions/*`), docs.waydro.id, 이슈 #1179, #1394, #2047, #2284, #2433.

## R26. 쉴 때 메모리 실측과 호스트별 예상 (DSA)

**실측 (2026-12-13, 이 PC, 1.1.1-dev.91, 지금 VM 구조):** 앱 창 없이 2분 뒤, 10분 동안 건드린 양. smaps를 영역마다 나눠 재고, 건드린 양은 영역 안 비율로 나눈 근사값이다. 측정 전에 쓰지 않는 메모리 약 375 MiB가 zram에 밀려나 있었다.

| Android 프로세스 전체 | 상주 | 10분 동안 건드림 |
| --- | --- | --- |
| PSS (공유를 한 번만) | 84 MiB | 58 MiB |
| private | 59 MiB | 46 MiB |
| 익명 | 41 MiB | 32 MiB |

많이 건드린 것(건드린 PSS / private): `system_server` 20.5 / 16.9, `networkstack` 13.3 / 9.9, Play 서비스 6.5 / 4.5, `adbd`(개발자 모드) 4.3 / 4.3, DSA 에이전트 1.9 / 1.8 MiB. 측정 도구가 약 3 MiB를 차지한다.

**호스트별 예상 (앱 없음):** 쉴 때 건드리는 Android 프로세스 약 45~50 MiB(PSS)에 커널을 더한 값이다. 커널 값은 추정이다.

| 호스트 | 커널 | 합계 |
| --- | --- | --- |
| Windows, macOS | 커널 프로세스 30~60 MiB | 약 75~110 MiB |
| Linux, Android | 통과로 줄어 20~40 MiB | 약 65~90 MiB |
| WASM | wasm 메모리는 줄일 수 없어 한 번 커진 만큼 남는다 | 따로 설계한다 |

남은 측정: 커널 프로세스의 실제 크기(지금 VM 커널은 회수 불가 slab 77, 페이지 표 28, vmalloc 41 MiB), 호스트가 건드리지 않은 페이지를 내보내는 속도, 앱이 떠 있을 때의 값.

## R27. DSL

DSL은 Linux 게스트를 Windows, macOS, Linux, Android에서 띄운다. 커널과 격리 칸 구조는 DSA와 같다.

### 배포판

- **기본 설치:** 모든 호스트에서 Ubuntu Server. Canonical의 공식 이미지를 고치지 않고 쓴다.
- **배포판 추가:** 다른 배포판을 골라 더 설치할 수 있다. Windows, macOS, Linux 호스트의 목록에서는 Zorin OS(무료판 Core)를 추천 항목으로 둔다. Zorin OS는 사용자가 고를 때 Zorin의 서버에서 받는다. Pro는 넣지 않는다.
- **기본 배포판 지우기:** 기본으로 설치된 것도 지울 수 있다.
- 배포판 이미지에는 사용자 영역만 있고, 커널은 DSL의 것을 쓴다.

### 그 밖의 구성

- **init:** systemd를 지원한다.
- **GUI 앱:** 앱 창마다 호스트 창 하나. 게스트 안의 Wayland 합성기가 창 표면을 호스트로 넘기고, X11 앱은 게스트 안의 XWayland로 돌린다. RDP를 거치지 않는다.
- **GPU:** DSA와 같은 경로.
- **호스트와 합치기:** 시작 메뉴(`.desktop` 파일), 클립보드, IME, 소리, 파일 공유, 터미널(`dsl shell`, Windows Terminal 등록).
- **WSL과의 관계:** 함께 설치할 수 있다. 사용자의 WSL 설정과 배포판은 건드리지 않는다.
- **바탕화면 모드:** DSL은 앱 창이 기본이다. 바탕화면을 띄우는 것은 DSX의 기능이다.

### DSL의 효율 구조

DSL은 DSA와 같은 원칙으로 자원을 쓴다. 고정된 메모리도, 두 번 드는 캐시도, 쉴 때 도는 불필요한 프로세스도 없다.

| 항목 | DSL |
| --- | --- |
| 커널 | DSL 전용 커널 프로세스 하나. DSA와 따로 둔다. 배포판을 여럿 설치해도 DSL 커널은 하나이고, 배포판끼리는 namespace로 나눈다 |
| 프로세스 | Linux 프로세스마다 호스트 프로세스 하나와 격리 칸 하나(Windows는 WHP, macOS는 Hypervisor.framework). Linux와 Android 호스트는 통과 |
| 메모리 | 고정 메모리, 부팅 예약, zram이 없다. 앱 메모리는 호스트 프로세스의 일반 메모리이고, 쉴 때는 호스트가 줄인다. 작업 관리자에 프로세스별로 보인다 |
| 파일 캐시 | 호스트의 페이지 캐시 하나만 쓴다. 배포판이 여럿이어도 같은 파일은 한 번만 캐시된다 |
| 파일 공유 | 호스트 파일은 가상 파일 시스템(9p, virtiofs) 없이 열고, 읽기·쓰기는 호스트에서 한다 |
| 네트워크 | 가상 NIC 없이 호스트 소켓 |
| 시작 | 커널 부팅이 없다. systemd는 앱을 여는 데 필요한 최소 대상만 올린다 |
| 창, GPU | 앱 창마다 호스트 창. 창 표면과 GPU 버퍼는 복사 없이 넘긴다 |

#### 쉴 때 도는 것 줄이기

Linux 데스크톱 배포판은 Android보다 상주 데몬이 많다. 앱 창 모드에서는 이것을 띄우지 않거나 필요할 때만 띄운다.

- **늘 도는 것:** systemd, journald(메모리 로그 크기 제한), D-Bus.
- **필요할 때만:** 사용자 세션의 서비스는 D-Bus나 소켓 활성화로, 부를 때 켜지고 쓸 사람이 없으면 꺼지게 한다.
- **띄우지 않는 것:** 데스크톱 셸, 파일 색인(tracker 등), 일정·연락처 서버, 화면 관련 설정 데몬처럼 호스트가 이미 하는 일.
- **주기 작업:** 패키지 목록 갱신, 설명서 색인, TRIM 같은 타이머는 묶거나 호스트가 쉬는 때에 돌린다.
- 포트를 기다리는 서버(sshd 등)는 사용자가 켤 때만 도고, 소켓 활성화를 쓴다.

메모리는 DSA와 같이 private과 공유(PSS)를 함께 재고 보고한다.

### DSL의 GPU 연산 (CUDA, PyTorch)

DSL에서 NVIDIA GPU로 학습할 때 WSL2보다 느려지지 않게 한다.

#### WSL2에서 느려지는 곳과 DSL

| 원인 | WSL2 | DSL |
| --- | --- | --- |
| 데이터 읽기 | `/mnt/c`의 Windows 파일을 9p로 읽음. 데이터셋이 Windows 쪽에 있으면 가장 큰 병목 | 호스트 파일을 가상 파일 시스템 없이 읽고 씀. 병목이 없다 |
| 메모리 | VM 메모리 상한(기본 호스트의 절반), pinned 메모리와 unified memory 제약. 큰 배치나 데이터 로더 워커가 많을 때 걸림 | VM이 없어 고정 상한이 없다. 학습 프로세스의 메모리는 호스트 프로세스의 일반 메모리 |
| GPU 명령 경로 | CUDA → `/dev/dxg` → VMBus → Windows 드라이버. 작은 커널을 자주 부르는 작업에서 느려짐 | 아래의 호스트별 경로 |

#### 호스트별 경로

- **Windows: CUDA 드라이버 API 원격.** 게스트의 `libcuda.so`를 DSL의 것으로 바꿔, CUDA 드라이버 API 호출을 호스트에서 Windows CUDA(`nvcuda.dll`)로 부른다. cuBLAS, cuDNN, PyTorch는 그대로 쓴다.
  - 비동기 호출(커널 실행, 비동기 복사)은 공유 메모리 링에 넣기만 하고 격리 칸을 나가지 않는다. 동기화할 때만 나간다.
  - Linux 프로세스의 메모리가 곧 호스트 프로세스의 메모리라서, 호스트 CUDA가 그 주소를 복사 없이 바로 쓴다.
  - CUDA 런타임이 쓰는 내부 함수 표(`cuGetExportTable`)까지 맞춘다.
  - dxg 방식(WSL2와 같은 `/dev/dxg`)은 쓰지 않는다. NVIDIA의 WSL 전용 라이브러리에 기대야 하고, ioctl마다 격리 칸을 나가야 하기 때문이다.
- **Linux: 통과.** `/dev/nvidia*`의 ioctl을 호스트의 NVIDIA 커널 드라이버로 그대로 보낸다. 게스트의 사용자 영역 드라이버는 호스트 드라이버와 같은 버전을 넣는다(Docker의 NVIDIA 컨테이너 방식).
- **Android:** 호스트 GPU 드라이버를 직접 쓴다(통과). CUDA는 해당 없다.
- **macOS:** Apple Silicon에는 CUDA가 없다.

#### DSA와 비교

|  | DSA | DSL |
| --- | --- | --- |
| 그래픽 | Vulkan API 원격, OpenGL ES는 그 위의 ANGLE | 같은 Vulkan 원격, OpenGL은 그 위 |
| 연산(CUDA) | 필요 없음 | Windows는 CUDA 드라이버 API 원격, Linux는 통과 |
| dxg | 쓰지 않음 | 쓰지 않음 |

Windows의 그래픽과 연산이 모두 API 원격 하나의 방식으로 맞춰진다.

## R28. 시스템 콜 비용

이 구조에서는 앱의 시스템 콜 하나가 격리 칸을 나갔다 오는 일(VM exit) 한 번이 된다. 2026-12-06에 이 비용이 성패를 가른다고 봤고, 아직 재지 않았다. 아래 수치는 모두 추정이다.

- **지금 VM 구조:** 커널이 VM 안에 있어 시스템 콜은 폰처럼 약 0.1µs. VM exit는 장치 입출력에서만 생긴다.
- **새 구조:** WHP의 exit 왕복은 수 µs로 본다. 시스템 콜마다 수십 배가 든다.
- **binder:** 호출 한 번에 시스템 콜 2~4번과 스레드 전환 두 번이 든다. futex와 epoll이 따라붙는다. 화면이 움직이는 동안 binder 호출은 초당 수천~수만 번이다.
- **결과:** 초당 시스템 콜 10만 번에 각 5µs가 더 들면 전환에만 CPU 코어 절반이 쓰인다. binder 왕복 지연은 대략 두 배가 된다. 백그라운드 서비스도 binder를 쓰므로 쉬는 동안에도 이 비용을 낸다.
- **동시성:** LKL은 사실상 CPU 하나로 돈다. Windows `arch/`는 커널이 여러 CPU에서 동시에 돌도록(SMP) 만들어야 한다.

줄일 방법의 후보(모두 미확인): 커널 없이 처리할 수 있는 가벼운 호출(`clock_gettime` 같은 vDSO)은 격리 칸 안에서 끝내고, binder처럼 자주 도는 경로는 한 번의 exit에 여러 일을 묶는다. 첫 시험은 **WHP exit 왕복 시간과, FLO를 쓸 때 Android의 초당 시스템 콜 수**를 재는 것이다.

## R29. DSX와 지난 결정

새 구조의 커널 exe와 격리 칸은 DSX의 Linux 게스트에도 그대로 쓸 수 있다. 그래서 DSX 저장소를 만드는 일과 함께 결정한다.

### DSX (Desktop Subsystem for Everything, 2026-12-05 논의)

- **목표:** Parallels보다 나은 경험. 다른 OS의 앱을 창 하나씩 호스트 앱처럼 띄우고, 게스트 바탕화면은 두 번째 화면 등에 보여 주며 창은 그 밖으로 뺀다. 바탕화면에서만 되는 기능이 있기 때문이다.
- **게스트는 진짜 OS:** Windows 게스트는 진짜 Windows를 Windows To Go처럼 가볍게. Wine은 경쟁 상대다. 같은 OS끼리의 조합은 뺀다.
- **코어는 두 저장소의 dsx/에:** 게스트 중립 코어는 두 저장소의 `dsx/`에 같은 내용으로 두고, Core sync가 양방향으로 맞춘다(겹치면 DSX 기준). 패키지 의존과 submodule은 쓰지 않는다. 코드는 DSA 안에서 중립 부분(합성기, 창 규칙, 전원, 메모리, 디스크, 업데이트)을 떼어 `dsx/`로 옮기는 방식으로 나뉜다. `session.rs`가 Android 프로토콜에 묶여 있는 것이 걸림돌이다.
- **DSA와 갈리는 원칙:** DSA는 화면 전체를 보여 주는 창을 두지 않지만, DSX는 바탕화면이 핵심 기능이다. 그래서 INTENT와 SPEC은 따로 둔다.

| 호스트 \ 게스트 | Linux | Windows | macOS |
| --- | --- | --- | --- |
| Windows | 1차 | 빼 | 안 함 (사용권) |
| Linux | 빼 | 1차 | 안 함 (사용권) |
| macOS | 2차 | 2차 (라이선스는 사용자 몫, GPU가 큰 일) | 빼 |
| Android, iOS | 보류 | 보류 | 안 함 |

새 구조와의 관계: 커널 exe + 격리 칸 방식은 Linux와 Android 게스트에 공용이다. Windows 게스트는 NT 커널이 비공개라 `arch/`를 바꿀 수 없으므로 VM이 남는다. macOS 게스트(XNU)는 커널 소스가 많이 공개돼 있지만 사용권 때문에 대상이 아니다.

### 지난 결정

- **DSA 저장소 INTENT_legacy D33 (2026-12-07):** 목표는 항상 켜져 있는 Android. 지킬 경계는 하이퍼바이저 격리, 진짜 Linux 커널, 키와 신원. 허물 경계는 메모리, 전원과 시간, 장치 독점, 네트워크, 파일 복사, 앱별 자원 표시. 새 구조는 진짜 커널과 키를 지키고, 하이퍼바이저 격리는 앱별 격리 칸과 AppContainer로 바꾼다. D33의 "검토한 대안"에서 시스템 콜 비용 때문에 측정 없이 택하지 않는다고 한 길이 이것이다.
- **DSA 저장소 INTENT_legacy D1:** 전용 VM(HCS). 새 구조가 바꾸는 결정이다.
- **Linux 호스트가 VM을 택한 경위:** 2026-10-16 INTENT는 호스트 커널 위 컨테이너였다. 11-05 구현이 QEMU VM으로 만들어졌고, 11-06 [PR 265](https://github.com/thisisthepy/desktop-subsystem-for-android/pull/265)에서 crosvm으로 바꾸며 INTENT도 VM이 됐다. 소유자 기억으로는 Waydroid와 비교해 보안을 택했다.
- **12-11 측정 (쉬는 DSA):** 실제 RAM 292 MiB, commit 1,015 MiB. Android 사용 약 570 MiB 중 프로세스 118, 파일 캐시 약 220, 게스트 커널과 예약 약 250. 대부분이 VM 안에 OS를 하나 더 둔 비용이다.
- **소유자가 못 박은 것:** 스냅숏 금지, Android 멈추기 금지, 호환 레이어 금지, 앱이 없을 때 실제 RAM 100 MiB 미만.

## R30. 고치지 않은 NT 커널을 우리 디스크로 켜기 (2026-12-28)

**질문.** Windows의 파일을 복사하지 않고, 고치지 않은 NT 커널을 PC에 있는 파일만으로 어디까지 켤 수 있는가.

**방법.** Samsung NT960XGP-G72AG(Core Ultra 7 155H, Windows 11 Pro 26300)에서 26H2의 커널을 격리 칸에 올렸다. 디스크는 PC의 `C:\Windows` 파일들을 읽힐 때 NTFS로 계산해 보이는 볼륨이고, 우리 Storport 가상 미니포트가 요청을 커널 프로세스에 넘긴다. 멈출 때마다 까닭을 하나씩 찾아 고쳤다.

| 멈춘 곳 | 까닭 | 고친 것 |
| --- | --- | --- |
| 디스크를 9번 읽고 기다림 | NTFS 드라이버를 그 볼륨에서 찾음 | 로더처럼 부팅 디스크의 파일 시스템을 함께 싣는다 |
| 0xED, 0xC00000A2 | 디스크가 쓰기를 거절함 | 쓴 블록을 희소 파일에 둔다 |
| 0xEF | 프로그램의 `syscall`이 꺼져 있음(EFER의 SCE) | 로더처럼 켜서 넘긴다 |
| 0x74, 0xC000003A | `System32\config`가 없음 | 부품이나 ISO에서 온 하이브를 넣는다 |
| 0x7B(부품만) | 드라이버 목록이 없음 | 부품의 매니페스트에 있는 `DriverDatabase`를 넣는다 |

**값.**

| 무엇 | 값 |
| --- | --- |
| 볼륨을 처음 만들 때 | 30~70초(다른 빌드가 도는 동안) |
| 그 뒤 켤 때 볼륨의 준비 | 1~16 ms |
| 커널을 시작하기까지 | 0.6초(설정 98 ms, 프로그램 453 ms) |
| 세션의 `smss.exe`까지 디스크를 기다린 시간(ISO) | 읽기 1.47초, 쓰기 0.11초, 모두 남기기 0.22초 |

**그 뒤에 멈춘 곳(같은 날).**

| 멈춘 곳 | 까닭 | 고친 것 |
| --- | --- | --- |
| 세션이 7초마다 새로 만들어짐(ISO) | 설정이 디스크를 `X:`로 불러 `dwm.exe`가 클래스를 찾지 못함 | 글로 된 값에서만 `C:`로 바꾼다 |
| 첫 켜기의 명령이 불리지 않음(ISO) | 복사용 이미지라는 표시(`Respecialize`) | 새 시스템이므로 0으로 둔다 |
| 0x74, 0xC000014C(부품만) | 키의 권리 자리에 글자가 들어감 | 권리로 바꾸고, 하이브를 게스트에 주기 전에 모두 검사한다 |
| 0xC000021A, 0xC0000022(부품만) | 부품이 말한 권리를 위 키의 것에 더하지 않고 그것만으로 읽음 | 보호된 것만 그것만으로 읽는다 |
| TCP의 RPC와 인쇄가 메모리 부족 오류 | 네트워크의 컴퓨터 이름이 없음 | 게스트의 이름을 적는다 |

이렇게 해서 ISO의 설정으로는 두 번째 켜기부터 `-setup` 없이 켜진다. 볼륨의 준비는 0.3~0.5 ms, 커널을 시작하기까지는 0.5~0.8초다. 

**부품만의 설정(2026-12-28, PR 651, 655, 660).**

| 멈춘 곳 | 까닭 | 고친 것 |
| --- | --- | --- |
| 프로그램이 0xC0150002로 끝남 | 매니페스트의 `windowsSettings`(`dpiAware` 등)가 쓰는 낱말이 `SMI\WinSxs Settings`에 없음 | 부품이 말하는 낱말을 넣는다 |
| 두 번째 켜기에서 `dwm.exe`가 되풀이해 끝남 | 16,344바이트가 넘는 값의 마지막 조각을 남은 길이만큼의 칸에 적었다. Windows가 첫 켜기에 그런 값을 지운다. 라이선스 정책(`ProductPolicy`)을 비롯한 13개가 모두 사라졌다(9fa99107c부터) | 마지막 조각도 온전한 크기의 칸에 적고, 켜기 전에 검사한다 |

고친 뒤 같은 디스크로 이어서 세 번 켜도 `dwm.exe`와 `LogonUI.exe`가 하나씩 남아 있다. `ProductPolicy` 하나만 뺀 디스크는 첫 켜기부터 `dwm.exe`가 12번 되풀이했으므로, 이 값이 없는 것이 까닭이다. 그 전에 의심한 세 가지(상품 이름, 정책의 내용, 없던 SMBIOS)는 까닭이 아니었다. 정책을 지운 것은 `sppsvc`가 아니다. `sppsvc`가 키를 넣기 전에 멈춘 디스크에도 정책이 없었다.

**메모리 압축을 끄는 값.** `Disable-MMAgent -MemoryCompression`은 `SOFTWARE\Microsoft\Windows NT\CurrentVersion\Superfetch`의 `AdminDisable`에 0x200을, `AdminEnable`에 0을 적는다(CI의 Windows 11 ARM64와 Server 2025에서 명령 앞뒤를 견줌, 실행 52179059779). 게스트에 이 값을 넣으니 압축 프로세스가 뜨지 않았다.

폴더의 목록을 짧은 이름과 함께 읽으면 이름 37,376개인 폴더 하나에 159.7초가 들고, 없이 읽으면 0.05초다.

**조심할 것.** 처음 만든 목록에는 PC의 지문 자료와 정품 인증 상태의 파일도 있었다. 이제 부품에 속한 파일만 보이고, 권한에 있던 이 PC의 계정 번호도 지운다.

**결정.** 이 길을 이어 간다. 세션은 화면 장치 없이도 로그인 화면까지 간다. 다음은 부품만의 설정과 앱을 여는 일이고, 그다음이 화면이다.

## R31. WSL이 배포판의 시간대를 맞추는 방법 (2026-12-28)

**질문.** WSL은 배포판이 호스트의 시간대를 따르게 하려고 정확히 무엇을 하는가. DSL은 무엇을 같게 하고 무엇을 낫게 하는가.

**방법.** 공개된 소스(microsoft/WSL, MIT, 커밋 `0629695b`)의 `src/windows/common/helpers.cpp`, `src/windows/service/exe/LxssUserSession.cpp`, `src/linux/init/timezone.cpp`, `WslDistributionConfig.h`를 읽었다. 배포판의 방식은 Debian의 `tzdata` 패키지(sid)의 `config`와 `postinst`에서 봤다. 코드는 옮기지 않았다. 켜 보지는 않았다.

| 하는 일 | WSL | DSL |
| --- | --- | --- |
| Windows의 이름을 IANA로 | `GetDynamicTimeZoneInformation`, `GetUserDefaultGeoName`(사는 나라), Windows에 든 ICU의 `ucal_getTimeZoneIDForWindowsID` | 같다 |
| 켤 때 | 배포판의 설정 메시지에 넣어 보낸다 | 첫 배포판이 켜지기 전에 보낸다 |
| 호스트에서 바뀔 때 | 숨은 최상위 창이 받는 `WM_TIMECHANGE`로 도는 배포판 모두에 보낸다. 메시지 전용 창에는 이 방송이 오지 않는다고 주석에 적혀 있다 | 같다. macOS는 `kNotifyTimeZoneChange`, Linux는 `/etc`의 inotify |
| `/etc/localtime` | 지운 뒤 `/usr/share/zoneinfo/<이름>`으로 링크를 만든다. 그 사이에는 링크가 없다 | 옆에 만들고 이름을 바꿔 한 번에 넣는다. 이미 맞으면 쓰지 않는다 |
| `/etc/timezone` | 늘 만들어 쓴다 | 있을 때만 쓴다. Debian과 Ubuntu의 새 `tzdata`는 이 파일을 지운다 |
| 배포판에 그 이름이 없을 때 | 기록만 남기고 그대로 둔다 | 옛 이름이나 새 이름으로 한 번 더 찾는다. 그래도 없으면 그대로 둔다 |
| `tzdata`가 없을 때 | 기록만 남긴다 | `/etc/localtime`도 없으면 링크를 만들어 두어 `tzdata`를 설치하는 순간 맞는다 |
| 사용자가 정한 시간대를 지키기 | `/etc/wsl.conf`의 `[time] useWindowsTimezone=false`(기본은 켜짐) | 같은 설정을 읽고, 설정 앱과 `dsl option <id> time-zone off`로도 끈다 |

**이름이 둘인 시간대.** ICU는 CLDR이 지켜 온 옛 이름을 준다. 인도는 `Asia/Calcutta`인데, Debian과 Ubuntu는 옛 이름을 `tzdata-legacy`라는 다른 패키지로 옮겼다(Debian trixie의 파일 목록에서 확인했다). 그 패키지가 없는 배포판에서는 WSL의 방식이 시간대를 맞추지 못한다. 그런 이름은 CLDR의 `common/bcp47/timezone.xml`에 `iana` 이름이 따로 적힌 19개다.

**조각으로 오는 배포판.** 파일의 이름은 설치할 때 모두 있으므로 확인에는 연결이 필요 없다. 내용은 늦게 올 수 있어서, 설치할 때 `tzdata` 패키지를 통째로 받아 두고 버리지 않는다(Debian trixie의 패키지 정보로 1,360 kB). 연결 없이 다른 시간대로 옮겨도 맞는다.

**결정.** DSL은 표의 오른쪽 열대로 한다.

## R32. 웹 브라우저(WASM) 호스트에서 DSL, DSG, DSW가 설 수 있는가 (2026-12-30)

**질문.** 소유자는 DSL의 호스트에 WASM을, DSW와 DSG의 호스트에 Android를 넣게 했고, DSW와 DSG가 WASM 위에서도 돌 수 있는지 검토하게 했다.

**방법.** DSA 저장소의 조사(R76, R146, R150)와 이 저장소의 결정(D12, D14)을 읽고, 웹에서 선례를 한 번씩 찾았다. 아무것도 만들거나 돌려 보지 않았으므로 아래는 모두 추론이다.

| 대상 | 답 | 까닭 |
|---|---|---|
| DSL | 가능해 보인다 | 커널은 DSA와 같은 `dsx/kernel/linux`이고 소스에서 wasm으로 지을 수 있다. 진짜 Linux 커널을 브라우저에서 돌린 선례가 있다(unkernel). 배포판의 프로그램은 미리 또는 실행할 때 wasm으로 번역해야 하고, 그 속도가 남은 물음이다 |
| DSG | 가능해 보인다 | XNU는 소스가 있어 Linux와 같은 길로 지을 수 있고, 프레임워크는 DSG가 직접 만든다. 앱의 arm64 기계어는 DSA의 Android 앱과 같은 번역기로 옮긴다. XNU를 wasm으로 지은 선례는 찾지 못했다 |
| DSW | 지금은 어렵다 | `ntoskrnl.exe`는 소스가 없어 커널까지 기계어를 번역해야 한다. DSW가 지원하는 26H2는 64비트뿐인데, 찾아본 브라우저 번역기(v86, CheerpX)는 64비트를 지원하지 않는다고 적는다. 커널의 자기 보호와 드라이버까지 번역한 코드로 맞게 돈다는 근거도 없다 |

읽은 것: https://github.com/copy/v86 , https://labs.leaningtech.com/cheerpx (둘 다 검색 결과의 발췌).

**Android 호스트의 DSW와 DSG.** 게스트의 커널이 Linux가 아니므로 DSL처럼 통과(D3)로 가지 못하고 프로세스마다 시스템 콜을 잡는 칸이 필요하다. Linux 호스트에서는 KVM을 쓰지만 보통의 Android 앱은 KVM을 열 수 없으므로, 무엇으로 잡을지를 먼저 정해야 한다.

**결정.** README와 D9의 표에 DSL과 DSG의 WASM, DSW와 DSG의 Android를 넣고 계획 단계임을 적는다. DSW의 WASM은 넣지 않는다.

## R33. kido: XNU를 작은 VM과 웹 브라우저에서 돌리는 프로젝트 (2026-12-30)

**질문.** 소유자가 kido와, macOS를 Chrome 탭에서 켠 화면을 올린 트윗을 보고 어떻게 한 것이고 우리와 구조가 어떻게 다른지 물었다.

**방법.** 공개 저장소 넷의 문서와, `kido-wasm`의 번역기와 장치 소스를 읽었다. 돌려 보지 않았다.

| 저장소 | 하는 일 | 라이선스 |
|---|---|---|
| [kido](https://github.com/kido-sh/kido) | Apple Silicon Mac(Virtualization.framework)과 ARM64 Linux(KVM)에서 컨테이너마다 작은 VM 하나. 터미널 프로그램만 돌고 GUI 앱과 x86_64 앱은 돌지 않는다 | Apache-2.0 |
| [darwin](https://github.com/kido-sh/darwin) (KidoDarwin) | 그 안의 시스템. 공개된 XNU(macOS 26.5), dyld, libSystem, launchd를 소스에서 짓고 드라이버를 더했다. PureDarwin에서 시작했다 | 파일마다 APSL-2.0, BSD, Apache-2.0. corecrypto는 NeoDarwin의 것에서 온 MPL-2.0이고, 감사를 받지 않았다고 스스로 적는다 |
| [kido-wasm](https://github.com/kido-sh/kido-wasm) | 브라우저 안의 ARM64 컴퓨터 전체 흉내. CPU, MMU, GIC, 타이머, PCIe, virtio 장치를 소프트웨어로 만들고, 게스트의 ARM64 코드를 쪽 단위로 WebAssembly로 번역한다(`crates/kirito`). Metal의 계산과 그리기는 WebGPU로 보낸다 | Apache-2.0 |
| [air2](https://github.com/kido-sh/air2) | Metal의 AIR을 SPIR-V, WGSL, MSL로 바꾸는 컴파일러 | Apache-2.0 |

**트윗의 화면.** Apple의 macOS 27.2.1(26B131)이 Chrome 탭에서 셸까지 켜졌다. 커널 이름(`RELEASE_ARM64_VMAPPLE`)과 기종(`VirtualMac2,1`)이 Apple이 VM용으로 내는 것이다. 만든 이가 적은 값은 가상 CPU 하나로 처음 켜기 8.10초, 스냅숏에서 513 ms이고, 화면의 최고 속도는 초당 2억 3,800만 명령이다. 데스크톱 화면은 다음 단계라고 적었다. 공개된 코드에서 Apple의 macOS를 켜는 부분은 찾지 못했다.

**구조의 차이.** kido는 VM이다. 웹에서는 하드웨어의 도움 없이 커널까지 모든 명령을 번역한다. DSG는 VM이 없고, XNU가 호스트의 프로그램 하나이며 앱마다 호스트 프로세스와 격리 칸이 있다. kido-wasm은 XNU를 wasm으로 지은 것이 아니므로 R32에서 찾지 못한 선례는 여전히 없다.

**쓸 만한 것(라이선스를 파일마다 확인한 뒤).** (1) `kirito`: DSA와 DSG의 웹 호스트에 필요한 ARM64에서 wasm으로의 번역기. (2) `air2`: `indium`, Iridium과 견줄 Metal 변환기. (3) KidoDarwin: launchd와 libSystem을 소스에서 지은 방법과 드라이버. DSG가 직접 만들기로 한 launchd에 참고가 된다.

## R34. Apple의 macOS, iPadOS, iOS를 DE로 끼우는 것과 App Store (2026-12-30)

**질문.** 소유자는 GalapagOS를 기본으로 두고, 그 구성 요소마다 Apple의 정식 것으로 바꿀 수 있게 하고, 데스크톱도 고르게 하고, Google Play처럼 App Store도 설치할 수 있게 하기로 했다. 무엇이 되고 무엇이 막히는지 묻는다.

**방법.** 2026-12-30에 웹에서 읽었다. 대부분 2차 자료이고, 우리가 돌려 본 것은 없다.

**Apple 기기가 아닌 곳의 macOS 27.** 하는 사람들이 있다.
- Snapintosh: Snapdragon X2 노트북 한 기종. 고치지 않은 커널을 EL2의 얇은 층 위에서 켜고 GPU 가속 데스크톱까지 간다. 켤 때마다 다른 Mac이 필요하고 소리와 잠자기는 되지 않는다(https://onarm.net/guides/arm-hackintosh-snapintosh).
- Ampere Altra Max 워크스테이션과 Raspberry Pi 5. 자작 Metal 드라이버로 AMD GPU를 쓴다(https://shattered.io/arm-hackintosh-macos-27-128-core-ampere-amd-metal-driver-dec-25/).

**약관.** Apple의 macOS 사용권은 Apple 상표가 붙은 컴퓨터에서만 설치하고 돌리게 한다. 위의 글들도 이 점을 적고, 공개된 프로젝트들은 Apple의 이미지를 나눠 주지 않는다. kido는 상용이나 실제 운영에 쓰기에는 위험이 크다고 보고 공개 판에 Apple의 파일을 쓰지 않는다.

**App Store.** 지금 되는 곳을 찾지 못했다.
- Raspberry Pi 5(macOS 27.2.1): 시스템 설정과 App Store의 Apple 계정 로그인이 실패한다는 2026-12-27의 보고(https://github.com/Cosmo/pectin/issues/72).
- Ampere: 계정을 쓰기 전에 기기를 Apple에 등록하는 데서 실패한다는 보고(https://github.com/geerlingguy/macos-on-ampere/issues/167).
- Apple 기기 위의 macOS VM: iCloud 로그인은 되지만 App Store는 되지 않는다는 시험(https://scaleninja.com/blog/apple-account-app-store-macos-vm/).
- [추론] Google Play는 등록하지 않은 기기도 계정으로 로그인할 수 있어 DSA에서 되지만, App Store는 Apple이 만든 기기임을 확인하는 단계가 먼저 있다. App Store에서 받은 앱의 암호도 등록된 기기에서만 풀린다.

**우리 구조에서 남는 문제.** [추론]
1. Apple의 프레임워크는 같은 판의 커널과 짝이다. DSG의 커널은 공개된 XNU로 짓는데 macOS 27의 XNU 소스는 아직 없다. 공개 판과 Apple이 싣는 커널 사이의 차이(비공개 확장, 코드 서명과 신뢰 검사, SPTM/TXM)를 어떻게 메우는지가 첫 물음이다.
2. 화면은 Apple의 WindowServer와 Metal 드라이버가 만든다. 호스트의 GPU로 잇는 드라이버를 우리가 만들어야 하고, 앱마다 호스트 창으로 나누는 길도 새로 찾아야 한다.
3. macOS 27은 arm64뿐이라 x86 호스트에서는 시스템 전체를 번역한다.
4. 구성 요소를 하나만 Apple의 것으로 바꾸는 것은 경계에 달려 있다. Apple의 프레임워크는 서로 공개되지 않은 기호와 메시지로 이어져 있고(AppKit과 WindowServer 등), 모두 dyld의 공유 캐시 하나에 묶여 배포된다. 그래서 공개 API만으로 이어지는 자리에서 나누고, 그러지 못하는 것은 한 계층으로 묶어 함께 바꾼다. 어디서 나뉘는지는 만들어 보기 전에는 모른다.
5. iPadOS와 iOS는 VM용으로 나온 판이 없고 실제 기기의 칩에 묶여 있어 macOS보다 훨씬 어렵다.

**iOS를 VM에서 켜는 예.** [vphone-cli](https://github.com/Lakr233/vphone-cli)(MIT)는 Apple Silicon Mac의 Hypervisor.framework에서 가상 iPhone을 켜고 화면까지 보인다. 보안 연구와 디버깅용이고, 부팅 롬과 보안 칩을 대신하는 자기 구현(OpenAVB, OpenSEP)을 쓴다. Apple 기기에서만 된다. iOS의 데스크톱이 실제 iPhone의 칩 없이 뜬다는 근거이지만, 우리 구조에는 VM이 없고 그 도구가 고치는 부분을 그대로 쓸 수 없다.

**iOS와 macOS 이미지의 암호.** iOS 18과 macOS 15부터 시스템 이미지는 AEA 파일이고, [ipsw 도구의 설명](https://blacktop.github.io/ipsw/docs/guides/aea)에 따르면 열쇠는 iOS와 macOS의 판마다 하나씩이다. 이것을 쓸지는 정하지 않았다(PROJECT Q46).

**결정.** INTENT D14와 D26에 적는다. 순서는 iOS를 먼저, iPadOS와 macOS는 그 뒤로 한다(2026-12-30 소유자).
