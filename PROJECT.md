# PROJECT

DSX의 로드맵이다. 앞으로 할 일과 아직 정하지 않은 것만 적는다.

- 왜 이렇게 만드는지와 결정: [docs/INTENT.md](docs/INTENT.md)
- 무엇을 약속하는지(요구사항과 수용 기준): [docs/SPEC.md](docs/SPEC.md)
- 조사와 측정: [docs/RESEARCH.md](docs/RESEARCH.md)
- 코어와 서브시스템의 모양: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

## 이 문서를 고치는 때

1. 릴리스할 때마다 고친다. 그 릴리스로 끝난 항목은 지우고 CHANGELOG에 남긴다.
2. 소유자가 답한 질문은 지우고, 답은 INTENT와 SPEC에 결정으로 적는다.
3. 새로 미루는 일이나 새로 생긴 질문은 생긴 그 변경에서 여기에 더한다. 다른 문서에는 이 문서의 항목을 가리키기만 한다.

## 구현 방향

새 구조는 아래 순서로 만든다. 각 단계는 "넘어가는 조건"을 보인 뒤에 다음 단계로 간다.

### 왜 재는 것부터 하는가

가장 큰 위험은 Windows `arch/`의 메모리 관리가 진짜 커널의 기대를 정확히, 빠르게 따르느냐다. 여기서 막히면 구조 전체가 막히므로 이것부터 시험한다(RESEARCH R20).

이 구조에서는 앱의 시스템 콜 하나가 격리 칸을 나갔다 오는 일(VM exit) 한 번이 된다. 2026-12-06에 이 비용이 성패를 가른다고 봤고, 아직 재지 않았다(RESEARCH R7, R28). 첫 시험은 **WHP exit 왕복 시간과, FLO를 쓸 때 Android의 초당 시스템 콜 수**를 재는 것이다.

### 단계

| 단계 | 할 일 | 넘어가는 조건 | 근거 |
|---|---|---|---|
| 0 | **기준선 재기.** 세 값은 Windows `arch/`를 만들기 전에 지금 DSA에서 먼저 잴 수 있다. 쉬는 Android가 건드리는 메모리, 초당 시스템 콜 수, CTS 기준 통과율이다. 여기에 WHP exit 왕복 시간을 더한다 | 네 값이 잰 환경(빌드, 기계)과 함께 RESEARCH에 있다. WHP exit 왕복과 초당 시스템 콜 수로 계산한 전환 비용이 RESEARCH에 있다 | INTENT D1, D4, RESEARCH R14, R26, R28 |
| 1 | **코어를 `dsx/`로.** DSA 안에서 게스트 중립 코드(합성기, 창 규칙, 전원, 메모리, 디스크, 업데이트)를 떼어 내 DSA의 `dsx/`로 옮긴다. 새로 따로 쓰지 않는다. Core sync가 그것을 DSX로 가져온다. `session.rs`가 Android 프로토콜에 묶여 있는 것이 걸림돌이다 | 두 저장소 `develop`의 `dsx/`가 같고(X-FR-19), 옮긴 뒤에도 DSA의 Windows 동작이 전과 같다는 시험이 있다 | INTENT D16, ARCHITECTURE §5 |
| 2 | **커널 `arch/`.** 커널 소스에서 `arch/` 하나만 새로 만들고 나머지(VFS, binder, SELinux, 네트워크, 스케줄러, 메모리 관리)는 진짜를 그대로 쓴다. 커널은 여러 CPU에서 동시에 돈다(SMP) | 커널이 VM 없이 호스트 프로세스 하나로 `/init`까지 가고, 변경이 `arch/` 아래에만 있다(X-FR-1, X-FR-15) | INTENT D1 |
| 3 | **격리 칸과 시스템 콜 전달.** 게스트 프로세스마다 호스트 프로세스 하나와 격리 칸 하나(Windows는 WHP, macOS는 Hypervisor.framework). `syscall` 명령이 그대로 걸려 커널 프로세스로 간다 | 앱 바이너리를 고치지 않고 시스템 콜이 커널 프로세스에서 처리되고, 칸 안의 코드가 붙여 준 메모리 밖을 못 읽는다(X-FR-2). 단계 0의 WHP exit 값을 이 구현에서 다시 잰다 | INTENT D2, D6 |
| 4 | **fork.** 진짜 커널이 COW를 결정하고, `arch/`는 공유 메모리 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓰기가 일어난 페이지만 나눈다 | 위험과 첫 시험 1: zygote의 fork에서 격리 칸에 메모리를 붙이고 떼는 비용과 COW 정확성(X-FR-3) | INTENT D2, RESEARCH R5 |
| 5 | **binder와 커널의 나머지 정확성.** | 위험과 첫 시험 2~4: binder의 메모리 매핑, 시그널·`futex`·`ptrace`, 커널 파일 시스템이 호스트 캐시를 쓸 때 `/data`의 쓰기와 일관성(X-FR-6) | INTENT D1, D4 |
| 6 | **서비스.** 켜고 끄는 관리는 게스트의 `init`이 계속 맡는다(DSL은 systemd가 앱을 여는 데 필요한 최소 대상만 올린다). 게스트의 프로세스 상태를 호스트의 우선순위와 메모리 우선순위로 잇는다 | 게스트 서비스가 각각 호스트 프로세스로 보이고(X-FR-2), 우선순위가 이어진다(X-FR-17) | INTENT D4, D11 |
| 7 | **HAL과 장치.** 게스트의 드라이버나 HAL 자리에 DSX 것을 두고, 커널 프로세스가 호스트 API를 다른 호스트 프로그램처럼 부른다(`dsx/hal/`). Linux 커널 호스트는 통과 | X-FR-7, X-FR-8의 수용 기준. Linux 호스트에서는 X-FR-4, X-FR-16 | INTENT D3, D5 |
| 8 | **창.** 게스트 창마다 호스트 창 하나(`dsx/window/`) | X-FR-9, X-FR-10의 수용 기준을 실제 하드웨어에서 손으로 확인한다(SPEC §6) | INTENT D7 |
| 9 | **메모리 확인.** 위험과 첫 시험 5: 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM | X-NFR-5를 잰 값으로 보인다. 단계 0의 기준선과 같은 방법으로 잰다 | INTENT D1, D4 |
| 10 | **게스트.** 단계 2~9의 커널 프로세스와 격리 칸 위에 DSL, DSW를 만든다. 어느 쪽이 먼저인지는 Q1이다 | L-*, W-*의 수용 기준 | INTENT D11, D12, D13 |
| 11 | **DSG.** DSX의 게스트 가운데 DSG가 가장 나중이다 | G-*의 수용 기준 | INTENT D14, D15 |

### 먼저 잴 것과 남은 측정

| 항목 | 내용 | 근거 |
|---|---|---|
| 시스템 콜 비용 | WHP exit 왕복 시간과, 앱을 쓸 때의 초당 시스템 콜 수 | RESEARCH R7, R28 |
| 쉬는 게스트가 건드리는 메모리 | 쉬는 Android가 실제로 건드리는 메모리 양. 가장 불확실한 값이다 | RESEARCH R10, R26 |
| 호환성 | Android 호환성 시험(CTS)을 지금 DSA와 새 구조에서 둘 다 돌려 통과율을 비교한다 | INTENT D1 |
| 커널 프로세스의 실제 크기 | 지금 VM 커널은 회수 불가 slab 77, 페이지 표 28, vmalloc 41 MiB. 호스트가 건드리지 않은 페이지를 내보내는 속도, 앱이 떠 있을 때의 값 | RESEARCH R10, R26 |
| 통과 목록 | Linux 커널 호스트에서 통과시킬 호출의 목록은 측정으로 정한다 | INTENT D3 |
| 커널 주소 상수 | `ntoskrnl.exe`의 높은 주소 상수 4,768곳을 종류별로 나누기 | RESEARCH R6 |

### 시스템 콜 비용을 줄일 후보

줄일 방법의 후보(모두 미확인): 커널 없이 처리할 수 있는 가벼운 호출(`clock_gettime` 같은 vDSO)은 격리 칸 안에서 끝내고, binder처럼 자주 도는 경로는 한 번의 exit에 여러 일을 묶는다.

## 열린 질문

| ID | 질문 |
|---|---|
| Q1 | DSL과 DSW 가운데 무엇을 먼저 하는가 |
| Q3 | 코드 서명에 어떤 인증서를 쓰는가 |
| Q4 | x86 PC에서 arm64 앱의 네이티브 코드 번역은 이 구조에서도 따로 필요하다. 어떻게 하는가 |

## 다시 확인할 것

설계 논의에서 기억에 기대어 적은 내용이다. 구현 전에 문서로 확인한다.

- Win32 API에는 fork가 없지만 NT 커널에는 있다. WSL1의 `lxcore.sys`는 NT 메모리 관리자에게 주소 공간을 copy-on-write로 복제하게 해서 fork를 처리했다. 사용자 모드에서도 `RtlCloneUserProcess`, `NtCreateProcessEx`로 부를 수 있다(RESEARCH R5).
- Windows Terminal 프래그먼트의 경로: 설치 프로그램이 모든 사용자용은 `%ProgramData%\Microsoft\Windows Terminal\Fragments\DSA`, 사용자별은 `%LOCALAPPDATA%\Microsoft\Windows Terminal\Fragments\DSA`에 JSON 파일을 둔다(SPEC L-FR-6).
