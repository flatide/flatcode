# Flatcode

Windows, Linux, macOS 터미널에서 ProperTee, Python, Bash, tcsh/csh 스크립트를 편집·실행·디버깅하는 풀스크린 에디터입니다. UTF-8, UTF-16, EUC-KR, CP949 파일을 열고 저장하며, 일반 입력 모드와 vi 방식의 명령·입력·비주얼 모드를 제공합니다.

## 빌드와 실행

운영체제와 CPU에 맞는 실행 파일을 선택하세요. Linux와 macOS에서는 `uname -m`으로 CPU 종류를 확인할 수 있습니다.

| 실행 환경 | 실행 예시 |
| --- | --- |
| Linux x86-64 (`x86_64`, musl 정적 링크) | `./dist/flatcode-linux-x86_64-musl example.tee` |
| GNU/Linux x86-64 (`x86_64`, glibc 2.17 이상) | `./dist/flatcode-linux-x86_64-gnu example.tee` |
| GNU/Linux ARM64 (`aarch64`, glibc 2.17 이상) | `./dist/flatcode-linux-aarch64-gnu example.tee` |
| macOS Apple Silicon (`arm64`) | `./dist/flatcode-macos-arm64 example.tee` |
| Windows x86-64 (PowerShell, 명령 프롬프트) | `.\dist\flatcode-windows-x86_64.exe example.tee` |

Windows에서는 [ConPTY를 지원하는 Windows 10 버전 1809 이상](https://learn.microsoft.com/en-us/windows/console/createpseudoconsole) 또는 Windows 11이 필요합니다. Windows Terminal에서 실행하는 것을 권장합니다. `Ctrl+V`, `F11` 등이 Flatcode에 전달되지 않으면 [Windows Terminal의 설정 → 작업](https://learn.microsoft.com/en-us/windows/terminal/customize-settings/key-bindings)에서 충돌하는 키 할당을 변경하세요.

Windows에서 `Ctrl+T`와 내장 ProperTee의 `SHELL`은 기본적으로 `cmd.exe`를 사용합니다. `dir`, `cd`, `exit` 등 명령 프롬프트 문법을 사용하세요. 실행 인자나 외부 DAP·LSP 명령에 공백이 있는 경로를 넣을 때는 `"C:\My Files\data.json"`처럼 큰따옴표로 묶으세요. `Output`에서 `C:\작업\결과.json` 같은 경로를 더블클릭하면 편집기로 엽니다.

GNU/Linux에서는 `getconf GNU_LIBC_VERSION`으로 glibc 버전을 확인하세요. x86-64에서 glibc가 없거나 2.17보다 낮으면 musl 정적 빌드를 사용하세요. 다운로드한 파일에 실행 권한이 없으면 `chmod +x dist/flatcode-linux-x86_64-gnu`처럼 해당 파일에 실행 권한을 부여하세요.

ProperTee 실행 파일을 지정할 수 있습니다. Python과 셸 스크립트의 인터프리터는 [언어별로 따로 설정](#python과-셸-스크립트)합니다. **명령줄 `--runtime`, 환경 변수 `FLATCODE_RUNTIME`, `PATH`에서 찾은 `propertee2`** 순서로 선택합니다. 같은 경로의 실행 파일을 교체하면 다음 실행부터 새 런타임이 적용됩니다. 별도 런타임이 없으면 기존 내장 엔진으로 실행합니다. 외부 런타임이 설치된 환경에서도 `flatcode --bundled`로 내장 엔진을 선택할 수 있습니다. 직접 지정한 경로를 열 수 없으면 오류를 표시합니다.

```sh
flatcode --runtime /opt/propertee/bin/propertee2 main.tee
export FLATCODE_RUNTIME=/opt/propertee/bin/propertee2
flatcode --version
```

`--version`은 Flatcode와 내장 엔진 버전, 선택한 외부 런타임의 경로와 버전을 표시합니다. 소스에서 빌드하려면 Rust 1.97 이상과 명세 v0.47.0을 반영한 ProperTee Rust 0.13.0 소스(`../propertee-rust`)가 필요합니다.

```sh
cargo build --release --locked
./target/release/flatcode
./target/release/flatcode --no-session
./target/release/flatcode example.tee
./target/release/flatcode --vi example.tee
./target/release/flatcode main.tee helpers.tee
./target/release/flatcode --split main.tee
./target/release/flatcode --split main.tee helpers.tee config.json
./target/release/flatcode --diff before.tee after.tee
```

파일 경로 없이 `flatcode`를 실행하면 마지막에 열어 둔 파일을 복원합니다. 경로를 지정하면 해당 파일만 열고, 새 경로는 처음 저장할 때 파일로 생성됩니다. 이전 세션을 유지한 채 빈 문서로 시작하려면 `flatcode --no-session`을 사용하세요.

기본 입력 방식은 일반 모드이며, 환경 변수 `PROPERTEE2_EDIT_MODE`를 `vi` 또는 `vim`으로 설정하면 vi 모드로 시작합니다. 실행 인자 `--standard` 또는 `--vi`가 환경 설정보다 우선합니다.

x86-64 Linux용 musl 정적 빌드를 갱신하려면 다음 명령을 사용하세요.

```sh
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --locked --target x86_64-unknown-linux-musl
install -m 755 target/x86_64-unknown-linux-musl/release/flatcode dist/flatcode-linux-x86_64-musl
```

GNU/Linux x86-64와 ARM64용 배포 파일은 Zig와 `cargo-zigbuild`로 크로스 컴파일합니다. 배포 빌드에는 Zig 0.17.0과 `cargo-zigbuild` 0.23.4를 사용합니다. 타깃 끝의 `.2.17`은 glibc 최소 버전을 지정합니다.

```sh
rustup target add x86_64-unknown-linux-gnu
cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu.2.17
install -m 755 target/x86_64-unknown-linux-gnu/release/flatcode dist/flatcode-linux-x86_64-gnu

rustup target add aarch64-unknown-linux-gnu
cargo zigbuild --release --locked --target aarch64-unknown-linux-gnu.2.17
install -m 755 target/aarch64-unknown-linux-gnu/release/flatcode dist/flatcode-linux-aarch64-gnu
```

Apple Silicon Mac에서 `cargo build --release --locked`로 빌드한 실행 파일은 `install -m 755 target/release/flatcode dist/flatcode-macos-arm64`로 갱신하세요.

Windows에서 직접 빌드하려면 Rust와 해당 도구 체인의 링커를 설치한 뒤 PowerShell에서 `cargo build --release --locked`를 실행하세요. 결과는 `.\target\release\flatcode.exe`입니다. macOS나 Linux에서 Windows 배포 파일을 만들 때는 Zig 0.17.0과 Python 3을 사용합니다.

```sh
rustup target add x86_64-pc-windows-gnu
PATH="$PWD/tools/windows:$PATH" cargo build --release --locked --target x86_64-pc-windows-gnu
install -m 755 target/x86_64-pc-windows-gnu/release/flatcode.exe dist/flatcode-windows-x86_64.exe
```

## 라이선스와 오픈소스 고지

Flatcode는 ProperTee Rust와 같은 BSD-3-Clause 라이선스로 배포합니다. 저작권자는 FLATIDE Inc.입니다. 소스나 실행 파일을 재배포할 때는 저작권 표시, 세 가지 조건, 보증 면책 조항과 함께 해당 제3자 고지도 제공하세요. [제품 라이선스](LICENSE) · [제3자 고지 전문](dist/THIRD-PARTY-NOTICES)

각 실행 파일에 `--licenses`를 붙이면 터미널에서 고지를 읽을 수 있습니다. 예를 들어 GNU/Linux ARM64에서는 `./dist/flatcode-linux-aarch64-gnu --licenses | less`를 실행하세요. OUTPUT에서 이미지를 열 때 호출하는 flateyes는 별도로 설치하는 프로그램입니다.

배포 빌드와 같은 Rust 도구 체인(현재 1.97.1)에서 `rustup target add aarch64-apple-darwin x86_64-unknown-linux-musl x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-pc-windows-gnu`로 다섯 대상을 준비하세요. 의존성을 갱신하면 빌드 전에 `python3 tools/third_party_notices.py`로 고지를 다시 생성하고, `--check`로 일치 여부를 확인하세요. Rust나 Zig 버전을 바꿀 때는 생성기에 기록된 런타임 버전과 `tools/licenses/`의 원문도 해당 릴리스와 대조하세요.

## 편집 키

| 키 | 동작 |
| --- | --- |
| `Alt+?` 또는 `F1` | 도움말에서 Flatcode 버전과 단축키 확인. `Esc`로 편집 화면에 복귀 |
| `F2` | 일반 모드와 vi 모드 전환 |
| `Ctrl+O`, `Ctrl+N` | 파일 브라우저 열기, 이름 없는 새 탭 만들기 |
| 하단 상태줄의 형식 클릭 | 현재 탭의 파일 형식 선택. 저장 전에도 구문 강조와 포맷팅을 사용할 수 있습니다. |
| `Ctrl+E` 또는 하단 인코딩 클릭 | 현재 탭의 저장 인코딩 선택. 메뉴에서 `r`을 누르면 원본을 다시 해석할 수 있습니다. |
| `Alt+←`·`Alt+→`, 탭 클릭 | 이전·다음 탭으로 이동하거나 클릭한 탭 선택 |
| 상단 파일명 드래그 | 파일 탭이나 나란히 열린 편집 창의 순서 변경 |
| `Alt+N` | 줄 번호 숨기기·표시. 기본은 표시이며 모든 탭, 분할 창, diff 화면에 함께 적용됩니다. vi에서는 `:set number`로 표시하고 `:set nonumber`로 숨길 수 있습니다. |
| `Alt+W` | 편집 창 자동 줄바꿈 켜기·끄기(기본 꺼짐). 모든 탭과 분할 편집 창에 적용되며 파일에는 줄바꿈이 추가되지 않습니다. vi에서는 `:set wrap`과 `:set nowrap`을 사용할 수 있습니다. |
| `Ctrl+D` | 현재 파일과 다른 파일을 좌우로 비교 |
| `Ctrl+P` 또는 파일 탭 더블클릭 | 열린 파일을 좌우로 나란히 편집하거나 탭 화면으로 돌아가기. 파일이 하나면 `Ctrl+P`로 함께 열 파일 선택 |
| `Ctrl+\`, `Ctrl+L` | 현재 파일의 좌우 분할 켜기·끄기, 입력할 창 전환 |
| `Ctrl+S`, `F6`, `Ctrl+W`, `Ctrl+Q` | 현재 탭 저장, 다른 이름으로 저장, 현재 탭 닫기, 편집기 종료 |
| 방향키, `Home`, `End`, `PgUp`, `PgDn` | 커서 이동. `Shift`를 함께 누르면 범위 선택 |
| 편집기에서 왼쪽 클릭·드래그 | 클릭으로 커서 이동, 드래그로 범위 선택. `Ctrl+C`로 복사 |
| 편집기에서 더블클릭 | 문자·숫자·밑줄(`_`)로 이어진 단어 선택 |
| `Shift+클릭`, `Ctrl+Alt+클릭` | 현재 커서 또는 드래그 시작점부터 클릭한 위치까지 선택 |
| 마우스 휠, 트랙패드 두 손가락 | 포인터가 놓인 소스, 터미널, 실행 출력 또는 디버거 변수 창을 위아래로 스크롤 |
| `Ctrl+C`, `Ctrl+X` | 선택 영역을 시스템 클립보드에 복사하거나 잘라내기. 선택이 없으면 현재 줄에 적용 |
| `Ctrl+V` | 포커스가 있는 편집기 또는 하단 터미널에 붙여넣기. 편집기에 선택 영역이 있으면 해당 범위를 교체 |
| `Alt+M` | 터미널에서 직접 드래그해 우클릭 메뉴로 복사. `Esc`로 편집 재개 |
| `Ctrl+Z`, `Ctrl+Y` | 실행 취소, 다시 실행 |
| `Ctrl+F`, `F3`, `Shift+F3` | 문자열 찾기, 다음 결과, 이전 결과 |
| `F5` | 문자열 모두 바꾸기. 찾을 문자열과 바꿀 문자열을 차례로 입력 |
| `Tab`, `Shift+Tab` | 단어 자동완성 또는 들여쓰기. 선택한 줄은 들여쓰기·내어쓰기 |
| `Ctrl+/` 또는 `Ctrl+7` | 선택한 줄의 주석 전환. 선택이 없으면 현재 줄에 적용 |
| `Alt+G`, `Ctrl+클릭` 또는 `Alt+클릭` | ProperTee 이름의 정의로 이동 |
| `Alt+H` 또는 이름 위에 마우스 올리기 | ProperTee 이름의 설명 표시. `Esc`로 닫기 |
| `F4` 또는 `Alt+Shift+F` | 문서 전체 포맷. vi 모드에서는 `:format`도 사용 가능 |
| `Ctrl+K` | 편집 중인 스크립트의 문법 검사 |
| `F7`, `F8`, `F9` | 스크립트 실행, 디버깅 시작·계속, 현재 줄 중단점 전환 |
| `Ctrl+F7`, `Ctrl+F8` | 인자와 이력을 사용해 실행·디버깅 시작. ProperTee에서는 실행 옵션도 선택 |
| `Ctrl+T` | 하단 터미널 열기·숨기기 |
| `Ctrl+G` | 터미널을 열어 둔 채 편집기와 셸 사이에서 입력 포커스 전환 |
| 하단 탭 클릭 | `Output`, `Terminal`, `Variables` 전환 |
| `Variables` 탭 또는 오른쪽 제목 더블클릭 | 변수 창을 오른쪽과 하단 사이에서 이동 |
| 하단 탭 줄 드래그, `Alt+↑`·`Alt+↓` | 공용 패널 높이 조절. `Alt+Shift+↑`·`Alt+Shift+↓`도 사용 가능 |

ETX에서 `F1`을 눌렀을 때 MATE 도움말이 열리면 편집 창에서 `Alt+?`를 누르세요. 한글·미국식 키보드에서는 `Alt+Shift+/`입니다. vi 명령 모드에서는 `:help` 후 `Enter`도 사용할 수 있습니다.

`F1`을 Flatcode에 전달하려면 ETX의 MATE 터미널에서 `gsettings set org.mate.terminal.keybindings help disabled`를 실행하세요. 이 설정은 현재 사용자의 MATE 터미널 창에 적용됩니다. 기본 단축키는 `gsettings reset org.mate.terminal.keybindings help`로 복원할 수 있습니다. [MATE 터미널 단축키 정의](https://github.com/mate-desktop/mate-terminal/blob/master/src/org.mate.terminal.gschema.xml.in#L467-L471)

`Ctrl+O`를 누르면 현재 파일이 있는 폴더가 열립니다. 이름 없는 문서에서는 작업 디렉터리에서 시작합니다. `↑`·`↓` 또는 휠로 항목을 고르고 `Enter`를 누르세요. 항목을 클릭해도 폴더에 들어가거나 파일을 엽니다. 경로 입력란이 비어 있을 때 `←` 또는 `Backspace`를 누르면 상위 폴더로 갑니다. `Esc`는 편집기로 돌아갑니다.

여러 파일을 한꺼번에 열려면 파일마다 `Tab`, `Ctrl+클릭` 또는 `Alt+클릭`으로 표시한 뒤 `Enter`를 누르세요. 경로는 하단 `Open:` 입력란에 직접 입력하거나 붙여넣을 수 있습니다. 상대 경로는 화면에 표시된 폴더를 기준으로 합니다. vi 명령 모드에서는 `:e`로도 브라우저를 엽니다.

### 파일 탭

파일을 두 개 이상 열면 화면 맨 위에 탭이 나타납니다. 탭을 한 번 클릭하면 해당 파일로 이동하고, 더블클릭하면 `Ctrl+P`와 같이 열린 파일을 나란히 표시합니다. 분할 화면에서 상단 파일명을 더블클릭하면 그 파일을 선택한 채 탭 화면으로 돌아갑니다.

상단 파일명을 마우스 왼쪽 버튼으로 누른 채 원하는 위치의 파일명 위로 끌어 놓으세요. 나란히 보기에서는 편집 창도 함께 이동합니다. 탭이 화면에 다 들어오지 않으면 양쪽 끝으로 끌어 잠시 멈추면 됩니다. `Esc`를 누르거나 탭 줄 밖에서 버튼을 놓으면 원래 순서로 돌아갑니다.

첫 번째 편집 줄은 탭 바로 아래에 있습니다. `*`는 저장하지 않은 변경을 뜻합니다. 이미 열린 파일을 고르면 해당 탭으로 이동합니다. 탭마다 내용, 커서·선택, 스크롤 위치, 실행 취소 기록과 중단점을 유지합니다. 실행 중이거나 디버거가 멈춰 있는 탭을 떠나도 해당 탭으로 돌아가 출력과 변수를 확인할 수 있습니다.

`Alt+←`·`Alt+→` 또는 탭 위의 마우스 휠로 이전·다음 탭에 갑니다. Mac에서는 `Alt`가 `Option`입니다. `Ctrl+Tab`을 구분해 전송하는 터미널에서는 `Ctrl+Tab`·`Ctrl+Shift+Tab`도 사용할 수 있습니다. vi 명령은 `:tabn`, `:tabp`, `:tabnew`입니다.

`Ctrl+W` 또는 vi의 `:q`는 현재 탭을 닫습니다. 마지막 탭을 닫으면 편집기를 종료합니다. `Ctrl+Q`로 전체를 종료할 때는 수정된 탭마다 저장·버리기·취소를 선택합니다.

**탭과 화면 복원** — `Ctrl+Q`로 종료한 뒤 파일 경로 없이 `flatcode`를 실행하면 탭 순서와 활성 탭, 여러 파일의 나란히 보기, 한 파일의 좌우 분할, 두 파일의 비교 화면을 복원합니다. 분할 비율과 입력 포커스, 각 창의 커서·스크롤 위치, 줄 번호와 자동 줄바꿈 설정도 기억합니다. 터미널이 좁아지면 활성 탭을 포함해 표시할 수 있는 만큼만 나란히 엽니다.

`session` 파일에 절대 경로와 화면 설정을 저장합니다. 상태 폴더의 기본 위치는 Windows에서 `%LOCALAPPDATA%\flatcode`, Linux와 macOS에서 `~/.local/state/flatcode`입니다. `XDG_STATE_HOME`이 절대 경로로 지정되면 그 아래의 `flatcode` 폴더를 우선합니다. 파일은 디스크에서 다시 읽으므로 저장하지 않은 편집 내용은 복구되지 않습니다. 저장한 적 없는 문서와 읽을 수 없는 파일은 건너뜁니다. 하단 패널 높이, `Variables`의 위치와 오른쪽에 둘 때의 폭은 다음에 해당 창을 열 때 적용합니다. 셸이나 스크립트, 디버거를 자동으로 실행하지 않습니다. `--no-session`을 붙이면 해당 실행에서는 세션을 읽거나 갱신하지 않습니다.

**편집기에서 선택과 복사** — 드래그하거나 더블클릭하면 기존 클립보드 내용이 유지됩니다. `Ctrl+C`를 누르면 선택한 코드가 시스템 클립보드와 편집기 클립보드에 일반 텍스트로 복사됩니다. 탭과 줄바꿈은 보존하고 색상·커서 이동 등의 터미널 제어 코드는 제거합니다. 드래그 중 `Esc`를 누르면 선택을 취소합니다.

편집기에서 `test::hello_2(x)`의 함수 이름을 더블클릭하면 `hello_2`만 선택되고 커서는 마지막 글자 `2`에 놓입니다. `→`를 한 번 누르면 선택이 풀리고 바로 뒤의 `(`로 이동합니다. 한글과 영문, 숫자, 밑줄은 한 단어로 묶고 공백, 괄호, 따옴표, 연산자 등은 경계로 사용합니다. 기호 자체를 더블클릭하면 선택 영역이 생기지 않습니다. 화면 폭에 따라 여러 줄로 표시된 단어도 한 번에 선택할 수 있습니다.

편집기, OUTPUT, Variables, 하단 터미널에서 드래그한 채 창의 첫 줄이나 마지막 줄에 포인터를 잠시 두면 그 방향으로 스크롤하면서 선택 범위가 늘어납니다. 포인터를 창 안쪽으로 옮기면 스크롤이 멈춥니다. OUTPUT, Variables, 하단 터미널에서는 버튼을 놓으면 선택한 텍스트가 바로 복사됩니다.

편집기에서 다른 앱의 텍스트로 기존 코드를 교체하려면 드래그, 더블클릭, `Shift+방향키` 또는 `Ctrl+A`로 범위를 선택하고 `Ctrl+V`를 누르세요. 여러 줄도 한 번의 `Ctrl+Z`로 되돌릴 수 있습니다. vi의 `p`와 `P`는 편집기 내부에서 복사하거나 삭제한 내용을 사용합니다.

**ETX·X11에서 붙여넣기** — 편집기에서 텍스트를 선택하고 `Ctrl+C`를 누르면 Flatcode가 ETX 세션의 X11 클립보드에 텍스트를 제공합니다. 별도로 설치할 복사 도구는 없습니다. 상태줄에 `Copied (X11 clipboard)`가 뜨면 같은 세션의 터미널에서 우클릭 → **붙여넣기(P)** 또는 `Ctrl+Shift+V`를 사용하세요. 편집기를 닫아도 다음 복사나 X11 세션 종료 전까지 붙여넣을 수 있습니다.

**터미널 메뉴로 복사하기** — 편집 창에서 `Alt+M`을 누르고 글자를 왼쪽 버튼으로 드래그한 뒤 우클릭 → **복사(C)** 를 선택하세요. MATE는 터미널 자체에 선택 영역이 생기면 이 메뉴를 활성화합니다. `Esc` 또는 `Alt+M`으로 편집을 재개하세요. 이때 복사되는 것은 화면에 표시된 텍스트이므로 여러 줄을 선택하면 줄 번호도 포함될 수 있습니다. 짧은 선택은 `Shift`를 누른 채 드래그해도 됩니다. [MATE 터미널의 복사 메뉴](https://github.com/mate-desktop/mate-terminal/blob/master/src/terminal-window.c#L1453-L1456)

상태줄에 `OSC 52 requested`가 보이면 편집기 내부 복사는 완료됐고, 시스템 클립보드 쓰기는 터미널에 요청한 상태입니다. ETX에서는 Flatcode를 실행한 셸에서 `echo "$DISPLAY"`를 확인하고 `xdpyinfo >/dev/null`로 같은 X 서버에 접속할 수 있는지 검사하세요. 인증 오류가 나오면 해당 ETX 세션의 Xauthority 설정을 확인하세요.

코드를 잠시 비활성화하려면 범위를 선택하고 `Ctrl+/`를 누르세요. 들여쓰기 뒤에 Python과 셸 스크립트는 `# `를, 그 밖의 파일은 `// `를 붙이고 빈 줄은 건너뜁니다. 이미 모든 줄이 주석이면 한 겹을 벗깁니다. 코드와 설명 주석이 섞인 범위에서도 같은 키를 두 번 누르면 원문으로 돌아옵니다. vi 명령 모드에서는 `:comment`로 코드 줄에만 주석을 추가하고 `:uncomment`로 주석을 한 겹 해제할 수 있습니다.

**드래그한 범위 조정** — 마우스 버튼을 놓은 뒤 새 끝점에서 `Shift+클릭`하세요. 처음 드래그를 시작한 위치는 고정됩니다. 선택 안쪽을 클릭하면 범위가 줄고 시작점을 지나면 반대 방향으로 선택됩니다. 휠로 다른 화면까지 이동한 뒤에도 같은 방식으로 조절할 수 있습니다. 복사할 때는 `Ctrl+C`를 누르세요.

ETX의 MATE 터미널처럼 [터미널이 Shift와 마우스 입력을 자체 선택에 사용하는 환경](https://github.com/GNOME/vte/blob/master/src/vte.cc)에서는 `Ctrl+Alt+클릭`으로 같은 범위를 선택할 수 있습니다. Mac 기본 터미널에서 스크롤 입력이 전달되지 않으면 보기 메뉴의 `Allow Mouse Reporting` 설정을 확인하세요. [Apple 터미널 사용 설명서](https://support.apple.com/guide/terminal/turn-on-mouse-reporting-trmlc69728a5/mac)

## 여러 파일 나란히 편집

`flatcode --split main.tee helpers.tee config.json`으로 실행하면 세 파일이 각각 세로로 나뉜 창에 열립니다. 편집 중에는 `Ctrl+P`로 열린 탭을 나란히 표시하세요. 파일이 하나면 파일 브라우저가 열립니다. 함께 편집할 파일을 `Tab`으로 표시하고 `Enter`를 누르세요.

창의 본문이나 상단 파일명을 클릭하거나 `Ctrl+L`로 다음 창에 이동하세요. 강조된 파일명이 입력 위치입니다. 휠은 포인터 아래의 파일을 스크롤하고, `Ctrl+S`는 입력 중인 파일을 저장합니다. 화면이 좁으면 현재 파일을 포함해 보이는 만큼 표시합니다. `Ctrl+L`로 화면 밖의 파일에도 이동할 수 있습니다.

두 창 사이의 세로 경계선(`│`)을 드래그해 바로 양옆 창의 폭을 조절하세요. 파일명 줄에서도 경계선을 잡을 수 있습니다. `Esc`는 드래그를 취소합니다. 키보드에서는 `Alt+Shift+←/→`로 현재 창의 오른쪽 경계선(마지막 창은 왼쪽)을 한 칸씩 옮깁니다. 디버거의 `Variables` 창을 오른쪽에 두면 이 단축키는 변수 창 경계선을 조절하며, 파일 사이의 경계선은 마우스로 옮길 수 있습니다.

분할 중 `Ctrl+O`로 파일을 추가하고 `Ctrl+W`로 현재 파일을 닫습니다. `Ctrl+P`를 다시 누르면 열린 파일과 수정 내용을 유지한 채 탭 화면으로 돌아갑니다. vi에서는 `:vsplit 경로`로 파일을 열고 `:only`로 분할을 해제하세요.

## 현재 파일 분할

편집기에서 `Ctrl+\` 또는 `Ctrl+4`를 누르면 현재 위치를 좌우에 띄우고 오른쪽 창에서 편집을 이어갑니다. 긴 파일에서 왼쪽에 함수 정의를 띄워 둔 채 오른쪽에서 호출부로 이동할 수 있습니다. `Ctrl+L`이나 클릭으로 입력할 창을 바꾸세요. 휠은 포인터가 있는 창만 스크롤합니다.

두 창 사이의 세로 경계선을 드래그하거나 `Alt+Shift+←/→`로 폭을 조절하세요. 분할 비율은 해당 파일 탭에 보관됩니다. 두 창은 커서·선택·스크롤 위치를 따로 기억하며, 파일 내용과 저장·실행 취소 기록을 공유합니다. 분할을 끄면 현재 입력 중인 창의 위치가 남습니다. vi 명령은 `:vsplit`과 `:only`이며, 터미널에서 바로 시작하려면 `flatcode --split main.tee`를 실행하세요.

## 두 파일 비교

편집기에서 `Ctrl+D`를 누르면 현재 탭을 왼쪽에, 다음 탭을 오른쪽에 표시합니다. 탭이 하나면 파일 브라우저에서 비교할 파일을 고르세요. 탭이 세 개 이상이면 비교 화면에서 `Tab`·`Shift+Tab`으로 오른쪽 파일을 바꿀 수 있습니다. vi 명령 모드에서는 `:diff` 또는 `:diff 경로`를 사용하세요.

비교에는 양쪽 탭의 저장 전 수정도 포함됩니다. 왼쪽의 `-`는 삭제, 오른쪽의 `+`는 추가이며, 수정된 줄은 좌우에 함께 표시됩니다. 줄바꿈만 다르면 `[LF]`, `[CRLF]`, `[CR]`로 형식을 표시합니다. `[no EOL]`은 마지막 줄 끝에 줄바꿈이 없다는 뜻입니다.

비교 화면은 읽기 전용입니다. `n`·`N`은 다음·이전 변경 구간으로 이동합니다. 방향키나 마우스 휠로 양쪽을 함께 스크롤하고, 긴 줄은 `←`·`→`로 확인하세요. `Esc`를 누르면 원래 탭의 편집 위치로 돌아갑니다.

## 하단 패널과 터미널

**탭 전환** — 실행하면 하단 패널에 `Output`이 표시됩니다. 탭 이름을 클릭해 `Terminal`을 열거나, 디버깅 중에 `Variables`를 확인하세요. 대괄호로 표시된 탭이 현재 화면입니다. 탭을 바꿔도 출력 기록과 셸 세션이 유지됩니다.

**변수 창 이동** — 기본 위치는 하단입니다. `Variables` 탭을 더블클릭하면 편집기 오른쪽으로 이동해 출력이나 셸과 함께 볼 수 있습니다. 오른쪽 창의 `Variables` 제목을 더블클릭하면 하단 탭으로 돌아옵니다.

**높이 조절** — 하단 탭 줄을 위아래로 드래그하거나 `Alt+↑/↓`로 한 줄씩 조절하세요. 드래그 중 `Esc`를 누르면 원래 높이로 돌아갑니다. 모든 하단 탭에 같은 높이가 적용됩니다.

편집하거나 디버깅하는 중에 `Ctrl+T`를 누르면 소스 아래에 터미널이 열립니다. vi 명령 모드에서는 `:terminal`도 사용할 수 있습니다. 처음 열 때는 현재 파일이 있는 디렉터리에서 시작합니다. 이름 없는 문서이거나 상위 디렉터리가 아직 없으면 Flatcode를 실행한 디렉터리에서 시작합니다. Windows에서는 `%COMSPEC%`(기본 `cmd.exe`), Linux와 macOS에서는 `$SHELL`(기본 `/bin/sh`)을 실행합니다.

**터미널을 보면서 편집하기** — 위쪽 소스를 클릭하면 그 위치에서 편집을 이어갑니다. 기존 커서 위치로 돌아가려면 `Ctrl+G`를 누르세요. 셸 명령은 계속 실행되고 새 출력도 하단에 표시됩니다. 다시 `Ctrl+G`를 누르거나 터미널을 클릭하면 셸에 입력할 수 있습니다. 터미널 제목의 `Editor focused`와 `Shell focused`가 현재 입력 위치를 알려줍니다.

셸에 입력하는 도중 중단점에 도달해도 `Terminal` 탭과 입력 포커스를 유지합니다. 하단 탭을 클릭하거나 `Ctrl+T`로 셸을 숨기면 중단 위치의 변수를 확인할 수 있습니다. `Ctrl+G`로 디버거에 돌아가 `F10`으로 한 단계 진행할 수도 있습니다.

셸에서 `pwd`, `ls`, `cd`(Windows 명령 프롬프트에서는 `cd`, `dir`)로 파일을 탐색하세요. 셸에 포커스가 있으면 방향키와 `Tab`은 셸에 전달되고, `Ctrl+C`는 셸에서 실행 중인 명령을 중단합니다. 터미널 위에서 마우스 휠이나 트랙패드로 최근 출력 1,000줄을 스크롤할 수 있습니다. 키보드에서는 `Shift+PgUp`과 `Shift+PgDn`을 사용하세요. `less`로 파일을 보는 중에는 같은 제스처로 파일 내용을 스크롤합니다.

긴 셸 명령과 출력은 오른쪽 끝에서 다음 줄로 이어집니다. 창 너비를 바꾸면 이전 출력도 새 너비에 맞춰 다시 줄바꿈됩니다.

**출력 복사** — 하단 터미널에서 마우스 왼쪽 버튼으로 글자를 드래그하고 놓으면 선택한 텍스트가 복사됩니다. 드래그 중에는 `Esc`로 취소할 수 있습니다. 여러 줄이나 스크롤해 둔 이전 출력도 선택할 수 있습니다. 화면 너비 때문에 꺾인 줄은 붙이고 실제 줄바꿈은 유지합니다.

**하단 터미널에 붙여넣기** — 편집기에서 텍스트를 선택해 `Ctrl+C`로 복사하고, `Ctrl+T`로 터미널을 열거나 `Ctrl+G`로 셸에 포커스를 옮긴 뒤 `Ctrl+V`를 누르세요. 터미널과 `Output` 창에서 드래그해 복사한 텍스트도 붙여넣을 수 있습니다.

셸이 붙여넣기 구분 모드(bracketed paste)를 사용하면 줄바꿈도 그대로 전달합니다. 이 모드를 사용하지 않으면 마지막 줄바꿈을 제거합니다. 여러 줄을 붙여넣을 때는 중간 줄바꿈이 `Enter`로 처리되어 명령이 즉시 실행될 수 있습니다.

편집기와 하단 터미널의 `Ctrl+V`는 Windows 클립보드, ETX의 X11 클립보드, 로컬 Mac의 클립보드 또는 Wayland 클립보드(`wl-paste`, 복사는 `wl-copy`)를 읽습니다. 클립보드가 비었거나 응답 시간이 초과되면 붙여넣지 않습니다. 디스플레이 전달이 없는 SSH 등에서 클립보드에 연결할 수 없으면 마지막 Flatcode 복사본을 사용합니다. 이때 외부 텍스트는 터미널 앱의 **붙여넣기**(MATE에서 `Ctrl+Shift+V`)로 입력하세요.

Mac 기본 터미널에서 SSH 화면을 직접 복사하려면 `⌘R`로 마우스 리포팅을 잠시 끄고 드래그한 뒤 `⌘C`를 누르세요. 다시 `⌘R`을 누르면 Flatcode가 휠과 드래그 입력을 받습니다. [Apple 터미널 키보드 단축키](https://support.apple.com/guide/terminal/trmlshtcts/mac)

`Ctrl+T`를 다시 누르면 편집 화면이나 디버거로 돌아갑니다. 터미널을 숨겨도 셸의 작업 디렉터리와 실행 중인 명령은 유지됩니다. 셸을 끝내려면 프롬프트에서 `exit`를 입력하세요. Linux와 macOS에서는 빈 프롬프트에서 `Ctrl+D`도 사용할 수 있습니다.

## 파일 인코딩

하단 상태줄의 `[UTF-8]` 같은 인코딩 표시를 클릭하거나 `Ctrl+E`를 누르세요. 방향키와 `Enter`, 숫자 키, 마우스 클릭으로 선택하고 `Esc`로 취소합니다. vi에서는 `:encoding`으로 메뉴를 열거나 `:set fenc=cp949`, `:set fenc=utf-8`처럼 지정합니다.

| 키 | 저장 인코딩 | 키 | 저장 인코딩 |
| --- | --- | --- | --- |
| `1` | UTF-8 (새 문서 기본값) | `2` | UTF-8 BOM |
| `3` | UTF-16 LE (BOM 포함) | `4` | UTF-16 BE (BOM 포함) |
| `5` | EUC-KR | `6` | CP949 |

**저장 인코딩 변경** — 선택한 인코딩은 현재 탭에만 적용됩니다. 인코딩만 바꿔도 `[+]`가 표시되고 `Ctrl+S`나 `F6`으로 저장할 때 파일에 반영됩니다. 기존 줄바꿈은 유지합니다. 표현할 수 없는 문자가 있으면 원본을 보존하고 오류를 표시합니다.

**한글이 깨져 보일 때** — 편집 전에 `Ctrl+E` → `r` → `5` 또는 `6`으로 원본 바이트를 EUC-KR 또는 CP949로 다시 해석하세요. 디스크의 파일은 그대로 유지됩니다. 저장하지 않은 변경이 있으면 다시 해석할 수 없습니다.

열 때 BOM을 먼저 확인하고, BOM이 없으면 유효한 UTF-8을 우선합니다. 나머지는 EUC-KR과 CP949로 판별합니다. ASCII만 포함하면 UTF-8로, CP949 확장 문자가 없는 한글 파일은 EUC-KR로 표시될 수 있습니다. UTF-16은 BOM이 있는 파일을 지원합니다.

## 파일 형식과 구문 강조

새 탭은 일반 텍스트로 시작합니다. **일반 텍스트에서 `F4`나 `Ctrl+K`를 누르면 형식 선택창이 열립니다.** 형식을 고르면 포맷팅이나 문법 검사를 바로 실행합니다. 예를 들어 JSON을 붙여넣고 `F4` → `2`를 누르면 저장 전에 들여쓰기를 정리할 수 있습니다. ProperTee를 검사하려면 `Ctrl+K` → `Enter`를 누르세요. `Esc`로 취소하면 원문과 형식을 유지합니다.

형식만 지정하려면 하단 상태줄의 형식을 클릭하세요. 숫자 키, 방향키와 `Enter`, 또는 마우스 클릭으로 선택합니다.

| 키 | 형식 | 키 | 형식 |
| --- | --- | --- | --- |
| `1` | ProperTee | `2` | JSON |
| `3` | Python | `4` | Bash |
| `5` | tcsh | `6` | csh |
| `7` | 일반 텍스트 | `0` | 자동 감지 |

선택은 현재 탭에만 적용되며 같은 문서의 분할 창은 함께 바뀝니다. vi에서는 `:filetype`으로 선택창을 열거나 `:set ft=tee`, `:set ft=json`, `:set ft=auto`처럼 지정할 수 있습니다. 이름 없는 문서에서는 Flatcode를 실행한 디렉터리를 기준으로 모듈을 찾습니다.

처음 저장하거나 다른 이름으로 저장하면 새 파일명으로 자동 감지합니다. 같은 이름으로 저장하거나 저장을 취소하면 선택을 유지합니다. 자동 감지할 때 확장자의 대소문자는 구분하지 않습니다.

- `.tee`, `.json` 파일에는 ProperTee 구문 강조와 문법 검사를 적용합니다.
- `.py` 파일에서는 Python 키워드, 내장 함수, 숫자, 주석과 여러 줄 문자열을 구분합니다.
- `.sh`, `.bash` 파일은 Bash로 처리합니다. `.bashrc`, `.bash_profile`, `.bash_login`, `.bash_logout`, `.bash_aliases`와 첫 줄에 `#!/bin/bash` 또는 `#!/usr/bin/env bash`를 지정한 확장자 없는 파일도 인식합니다.
- `.tsh`, `.tcsh`, `.csh` 파일에서는 셸 제어문, 내장 명령, 변수, 숫자, 문자열, 주석을 구분합니다. 큰따옴표 안의 `$HOME`은 변수로, 작은따옴표 안의 `$HOME`은 문자열로 표시합니다.
- 그 밖의 파일과 이름 없는 새 문서는 기본적으로 흰색 일반 텍스트로 표시하며 `Tab`은 들여쓰기에 사용됩니다.

**괄호 짝 강조** — 일반 모드와 vi 모드에서 `()`, `{}`, `[]`의 여는 괄호나 닫는 괄호에 커서를 두면 짝을 굵은 글씨와 밑줄로 표시합니다. 구문 강조가 켜진 파일에서는 문자열·주석 안의 괄호를 건너뛰고 짝에 노란 배경을 더합니다. 일반 텍스트에서는 모든 괄호를 대상으로 합니다. `([)]`처럼 중첩 순서가 어긋나면 짝을 표시하지 않습니다.

## Python과 셸 스크립트

`Ctrl+K` 또는 vi의 `:check`는 저장하지 않은 버퍼를 실행 없이 검사합니다. 오류 위치가 있으면 해당 줄로 이동합니다. `F7`은 파일이 있는 폴더에서 실행하고, `F8`은 디버깅을 시작하거나 계속합니다. `Ctrl+F7`과 `Ctrl+F8`으로 인자를 입력할 수 있습니다. 예를 들어 `"two words" 한글`은 두 인자로 전달됩니다. ProperTee 전용 옵션은 적용되지 않습니다.

| 파일 | 기본 실행 파일 | 실행 파일 지정 | 문법 검사 |
| --- | --- | --- | --- |
| `.py` | `python3` (Windows는 `python`) | `FLATCODE_PYTHON` | Python `compile()` |
| `.sh`, `.bash` | `bash` | `FLATCODE_BASH` | `bash -n` |
| `.tcsh`, `.tsh` | `tcsh` | `FLATCODE_TCSH` | `tcsh -f -n` 및 블록 검사 |
| `.csh` | `csh` | `FLATCODE_CSH` | `csh -f -n` 및 블록 검사 |

저장된 내용과 다르면 임시 복사본을 사용합니다. 이때 `__file__`이나 `$0`은 임시 경로일 수 있습니다. 표준 입력이 필요한 프로그램은 `Ctrl+T`로 하단 터미널을 열어 실행하세요. 디버깅 중에는 `F9`로 중단점을 설정하고 `F10`으로 한 줄씩 실행하며 `F12`로 중지합니다. `e`로 여는 Evaluate는 일시정지 중에 사용할 수 있습니다.

Windows에서 Bash·tcsh·csh를 실행하거나 검사하려면 Windows용 인터프리터를 설치하고 위 환경 변수로 경로를 지정하세요. 내장 셸 디버거는 Unix 신호를 사용합니다. Windows에서 셸 스크립트를 디버깅하려면 [외부 DAP 서버](#외부-디버거-설정)를 지정하세요. Python 디버깅에는 Windows에서도 `debugpy`를 사용합니다.

### Python

구문 강조, 문법 검사와 실행에는 별도 Python 패키지가 필요 없습니다. `F8`은 선택한 Python 환경에 설치된 `debugpy`를 사용합니다. `F4`는 `PATH`의 `ruff` 또는 `FLATCODE_RUFF`로 지정한 실행 파일을 사용합니다. 결과는 편집 버퍼에만 적용되며 한 번에 실행 취소할 수 있습니다.

```sh
export FLATCODE_PYTHON="$PWD/.venv/bin/python"
"$FLATCODE_PYTHON" -m pip install debugpy ruff
export FLATCODE_RUFF="$PWD/.venv/bin/ruff"
# Pyright가 설치되어 있으면 선택적으로 사용
export FLATCODE_PYTHON_LSP="pyright-langserver --stdio"
flatcode main.py
```

`FLATCODE_PYTHON_LSP`를 지정하면 각 Python 탭에서 해당 언어 서버를 시작합니다. 편집 후 서버가 보낸 진단 중 우선순위가 높은 하나를 상태줄에 표시합니다. 식별자나 `.` 뒤에서 `Tab`을 눌러 후보를 찾고 `Enter`로 적용합니다. 단어 치환만 지원하며 스니펫과 추가 import 편집은 적용하지 않습니다.

### Bash

`Ctrl+K`로 현재 버퍼를 검사하면 Bash가 보고한 오류 줄로 이동합니다. 일반 실행과 검사 시 사용자 시작 파일과 `BASH_ENV`를 읽지 않습니다. `Tab`은 내장 명령, 키워드와 현재 문서에서 선언한 변수를 완성합니다. 예를 들어 `APP_NAME=demo`를 선언한 뒤 `$APP_N`에서 `Tab`을 누르면 `$APP_NAME`으로 완성됩니다.

Linux와 macOS에서 `F8`은 Python 3.9 이상과 Bash를 사용합니다. `F11`은 함수 진입, `F10`은 한 단계 실행, `Shift+F11`은 함수 복귀입니다. 일시정지 중 `e`를 눌러 `$name`, `$1`, `$#`, `$?` 같은 변수 값을 조회할 수 있습니다. 셸 명령이나 임의의 식은 평가하지 않습니다.

내장 디버거는 Bash의 `DEBUG` 트랩을 사용합니다. 서브셸과 `source`로 읽은 파일 내부에서는 멈추지 않습니다. 디버그 실행은 `PIPESTATUS`에 영향을 주거나 스크립트 자체 트랩과 충돌할 수 있습니다. 이 동작에 의존하는 스크립트는 `F7`로 확인하세요.

`F4` 포매팅은 `PATH`의 [shfmt](https://man.archlinux.org/man/extra/shfmt/shfmt.1.en) 또는 `FLATCODE_SHFMT`로 지정한 실행 파일을 사용합니다. 추가 진단과 자동완성은 [Bash Language Server](https://github.com/bash-lsp/bash-language-server)를 설치하고 아래와 같이 선택할 수 있습니다.

```sh
export FLATCODE_BASH_LSP="bash-language-server start"
flatcode deploy.sh
```

### tcsh/csh

`Tab`으로 내장 명령과 제어문, 현재 파일에서 선언한 변수 이름을 완성합니다. 셸이 위치를 보고하지 않는 오류는 메시지만 표시합니다. 일반적인 `if`, `foreach`, `while`, `switch`의 닫는 명령 누락도 검사합니다. 여기 문서(`<<`)가 있으면 추가 블록 검사는 생략합니다.

Linux와 macOS에서 `F8`은 Python 3.9 이상과 해당 셸을 사용합니다. Flatcode에 포함된 어댑터가 임시 복사본에 중단 지점을 삽입하므로 원본은 바뀌지 않습니다. 한 파일의 논리적 명령 줄 단위로 이동하고, `source`로 읽은 파일 내부에는 진입하지 않습니다. 여기 문서는 지원하지 않습니다. Evaluate에서 `$status`, `$argv[1]` 또는 Variables에 표시된 변수 이름을 입력해 값을 조회할 수 있습니다.

### 외부 디버거 설정

다른 표준 입출력 방식의 DAP 서버를 쓰려면 `FLATCODE_PYTHON_DAP`, `FLATCODE_BASH_DAP`, `FLATCODE_TCSH_DAP` 또는 `FLATCODE_CSH_DAP`에 실행 명령과 인자를 지정하세요. 명령은 셸 확장 없이 실행됩니다. 어댑터는 `launch`의 `program`, `cwd`, `args`, `stopOnEntry`와 `initialized` 이벤트, `configurationDone` 요청을 지원해야 합니다.

## ProperTee 편집

### ProperTee 언어 서버

ProperTee Rust 0.11.0부터 `--lsp`를 지원합니다. 첫 `.tee` 탭을 열면 Flatcode가 선택한 런타임의 `--help`에서 지원 여부를 확인하고, 열려 있는 모든 `.tee` 탭이 언어 서버 하나를 공유합니다. 저장하지 않은 편집 내용도 서버에 전달됩니다.

- 오류나 잘못 입력한 내장 함수 이름이 있으면 하단에 `LSP 행:열`과 진단 내용을 표시합니다. 모듈을 저장하면 그 모듈을 가져온 탭도 다시 검사합니다.
- 내장 함수는 청록색, 사용자 함수는 파란색으로 표시합니다. `PROG` 뒤에서 `Tab`을 누르면 `PROGRESS`가 완성되고 `(`를 입력하면 `PROGRESS(value)`가 나타납니다.
- `::` 뒤에서 `Tab`을 누르면 전역 이름을, `alias::` 뒤에서는 해당 모듈의 공개 함수를 제안합니다.

```sh
# 실행과 편집에 같은 Rust 런타임 사용
flatcode --runtime /opt/propertee/bin/propertee2 main.tee

# 실행은 기존 런타임으로 유지하고 편집에만 별도 서버 사용
FLATCODE_PROPERTEE_LSP="/opt/propertee/bin/propertee2 --lsp" flatcode main.tee

# 이 세션에서 ProperTee 언어 서버 끄기
FLATCODE_PROPERTEE_LSP="" flatcode main.tee
```

`FLATCODE_PROPERTEE_LSP`에 지정한 명령은 `--bundled`에서도 적용됩니다. 별도 지정이 없고 런타임이 `--lsp`를 지원하지 않거나 서버 연결이 끊기면 내장 편집 기능을 사용합니다. `.json`은 기존 처리를 유지합니다. `Ctrl+K` 검사와 실행·디버깅은 선택한 런타임을 사용합니다.

`.tee` 파일에서 `F1` 또는 `Alt+?`를 누르면 도움말 하단에 연결 상태가 나타납니다. Flatcode는 서버가 알리는 지원 기능에 따라 Hover, 정의 이동, 포맷팅을 각각 요청합니다. `ProperTee LSP | Hover, Definition, Format`이 보이면 세 기능을 모두 서버에서 처리합니다. 초기 0.11.0 배포본처럼 기본 기능만 제공하는 서버에는 `ProperTee LSP basic`이 표시됩니다. 지원하지 않는 기능은 Flatcode가 직접 처리합니다.

확장 서버는 열린 모듈의 미저장 내용을 기준으로 Hover, 정의 이동, 자동완성, 매개변수 안내를 제공합니다. 반면 가져온 모듈의 오류 진단과 실행에는 디스크에 저장된 내용을 사용합니다. 변경한 모듈을 실행에 반영하려면 먼저 해당 탭을 저장하세요.

### 모듈에서 다른 모듈 가져오기

ProperTee 명세 v0.47.0부터 모듈도 파일 첫머리에 `import`를 쓸 수 있습니다. [예제](sample/21_nested_imports.tee)를 열고 `F7`을 누르면 `1500 KRW`와 `15 EUR`가 출력됩니다.

```sh
flatcode --bundled sample/21_nested_imports.tee
```

- 실행 중에는 모든 모듈이 시작 파일의 폴더를 기준으로 경로를 해석합니다. [shop/invoice.tee](sample/shop/invoice.tee)에서도 같은 폴더의 [currency.1.tee](sample/shop/currency.1.tee)를 `import shop.currency as money`로 가져옵니다. `money`는 이 파일에서만 사용할 수 있습니다.
- 버전을 생략하면 가장 큰 버전 번호를 선택합니다. 같은 버전으로 해석된 모듈은 별칭이 달라도 한 실행에서 전역 값을 공유합니다. 다른 버전은 상태를 따로 유지합니다.
- 모듈만 열어 편집하거나 `Ctrl+K`로 검사하면 현재 폴더와 모듈 경로가 될 수 있는 상위 폴더 중 가장 많은 import를 찾는 곳을 사용합니다. 동률이면 가까운 폴더를 선택합니다. **실행과 디버깅은 시작 파일 탭에서** `F7` 또는 `F8`을 누르세요. 간접적으로 가져온 모듈에도 `F9`로 중단점을 설정하거나 `F11`로 들어갈 수 있습니다.

외부 런타임이나 별도로 지정한 언어 서버도 v0.47.0을 지원해야 합니다. 이전 버전에서 중첩 import를 거부하면 `FLATCODE_PROPERTEE_LSP` 설정을 해제하고 `--bundled`로 실행하세요.

### 자동완성과 함수 탐색

키워드, 내장 함수, 숫자, 문자열, 주석을 구분해 표시합니다. `PRI` 뒤에서 `Tab`을 누르면 `PRINT`, `PRINTF`가 나타납니다. 후보가 하나면 즉시 적용되고, 여러 개면 방향키나 `Tab`으로 고른 뒤 `Enter`로 적용합니다. 현재 문서의 식별자도 후보에 포함됩니다.

`import module.test as test`를 선언한 뒤 `test::`에서 `Tab`을 누르면 해당 모듈의 최상위 함수 목록이 열립니다. 이름이 `_`로 시작하는 함수는 자동완성 후보에서 제외합니다. 후보가 하나여도 목록을 표시합니다. `test::he`처럼 이름을 일부 입력하면 일치하는 함수만 제안합니다. `import module.test.2 as test`처럼 버전도 지정할 수 있습니다.

**Mac 마우스 조작** — `Ctrl+클릭`으로 우클릭 메뉴가 뜨면 터미널에서 `Option+클릭`을 Flatcode로 전달하도록 설정하고 이 조합으로 함수 정의로 이동하세요. `Output`의 파일 경로는 더블클릭으로 열 수 있습니다. 파일 브라우저에서는 `Tab`으로 여러 파일을 표시할 수 있습니다.

**정의로 이동** — 일반 모드와 vi 모드에서 이름에 커서를 두고 `Alt+G`를 누르거나 이름을 `Ctrl+클릭` 또는 `Alt+클릭`하세요. 사용자 함수, 변수, 매개변수, import 별칭의 정의로 이동해 이름을 강조합니다. `test::hello()`의 `test`는 import 선언으로, `hello`는 모듈 안의 함수로 이동합니다. 모듈이 열려 있으면 미저장 내용에서 찾고, 닫혀 있으면 새 탭에서 엽니다. 확장 서버에서는 `import` 선언의 모듈 이름이나 별칭에서 `Alt+G`를 누르면 해당 모듈의 첫 줄로 이동합니다.

**이름 설명(Hover)** — `Alt+H`를 누르거나 마우스를 이름 위에 0.5초간 두세요. 마우스로 확인해도 편집 커서는 그대로입니다. 내장 함수는 사용법·설명·반환값, 사용자 함수는 매개변수, 변수와 매개변수는 정의된 행을 보여 줍니다. 확장 서버는 함수 선언 바로 위의 주석, 내장 함수의 실패 조건, 모듈 경로, `_ARGS`와 `_PROPS` 설명도 제공합니다. 내장 도움말은 `LC_ALL`, `LC_MESSAGES`, `LANG` 순으로 확인해 한국어 환경에서는 한국어로, 그 외에는 영어로 표시합니다. `Esc`로 닫습니다.

**함수 매개변수 안내** — 일반 모드나 vi 입력 모드에서 함수 이름 뒤에 `(`를 입력하면 커서 근처에 매개변수 목록이 나타납니다. 예를 들어 `SUBSTRING("hello",`까지 입력하면 `SUBSTRING(s, start, [length])`에서 `start`가 강조됩니다. 대괄호는 선택 인수, `...`는 가변 인수를 뜻합니다. 내장 함수, 현재 문서에 선언한 함수, 가져온 모듈의 함수를 지원합니다. 중첩 호출에서 `)`를 입력하면 바깥 함수 안내로 돌아갑니다. `Esc`로 안내를 닫을 수 있으며 vi에서는 명령 모드로 돌아갑니다.

v0.40.0에서는 기존 `on error`와 `on stop`을 각각 `onerror`와 `onstop`으로 붙여 씁니다. 오류 정보를 쓰려면 스크립트 첫머리(`import`가 있으면 그 뒤)에 `onerror failure do`를 두고, 기존 `_ERROR.message`를 `failure.message`로 바꾸세요. 함수 끝의 `onstop why do`에서는 `STOP_THREAD(["copy", "index"], "취소")`로 전달한 사유를 `why.message`로 읽습니다. `KILL_THREAD`는 처리기를 건너뜁니다.

`Enter`는 ProperTee 블록 깊이에 맞게 들여씁니다. `F4`는 들여쓰기와 토큰 사이의 공백을 정리합니다. 닫히지 않은 문자열이나 블록 주석이 있으면 해당 위치를 표시합니다. 서버가 포맷을 거부하거나 편집 범위가 겹치면 원문을 유지합니다. 함수명·문자열 등 코드의 토큰을 바꾸거나 `return` 뒤의 줄바꿈처럼 코드가 있는 행을 합치거나 나누는 편집도 적용하지 않습니다. 포맷 결과는 한 번에 실행 취소할 수 있습니다.

`.json` 파일에서 `F4`, `Alt+Shift+F` 또는 vi 모드의 `:format`을 사용하면 객체의 각 속성과 배열의 각 원소를 한 줄씩 표시합니다. 중첩할 때마다 공백 4칸을 들여쓰고 빈 객체와 빈 배열은 `{}`, `[]`로 유지합니다. JSON 문법에 오류가 있으면 원문을 그대로 두고 하단에 원인을 표시합니다.

`Ctrl+K` 또는 vi의 `:check`는 저장이나 실행 없이 현재 버퍼의 문법, 처리기 위치, 중첩 import와 순환 참조를 검사합니다. 외부 런타임이 `--check`를 제공하면 해당 런타임을 사용합니다. 이 옵션이 없는 경우 내장 검사기를 사용하고 결과에 `(bundled parser)`를 표시합니다. 검사를 통과하면 하단에 `Syntax OK`가 나타납니다. 가져온 모듈에 오류가 있으면 현재 탭에서 해당 모듈로 이어지는 import 행으로 이동하고, 하단에 원인과 실제 오류 파일의 위치를 표시합니다.

## ProperTee 실행과 디버깅

`F7`은 **현재 편집 버퍼**를 새 ProperTee 런타임에서 실행합니다. 저장 전 수정과 이름 없는 문서도 실행할 수 있습니다. 내장 엔진과 `--show-result`를 제공하는 외부 런타임에서는 일반 실행 로그 뒤에 최종 결과도 표시됩니다. 예를 들어 `PRINT("log")` 다음 줄에서 `return 42`를 실행하면 로그와 반환값을 함께 볼 수 있습니다. 이전 외부 런타임은 기존 CLI 출력을 표시합니다. 최종 결과만 JSON으로 보려면 `--result-only`를 선택하세요. 오류에 현재 문서의 위치가 있으면 해당 줄에 `!`가 표시됩니다.

**실행 중 편집** — 일반 실행(`F7`) 중 `Esc`를 누르거나 소스를 클릭하면 실행을 계속하면서 편집할 수 있습니다. vi 입력 모드에서는 `Esc` 한 번으로 명령 모드에 돌아갑니다. 실행 중인 스크립트는 시작 당시의 코드를 사용합니다. 출력 창을 클릭하거나 `Alt+O`를 누르면 다시 키보드로 출력을 탐색할 수 있습니다. 편집 중에도 `F12`로 실행을 중지할 수 있습니다.

실행·디버깅이 끝나거나 오류 또는 중지로 종료되어도 해당 파일 탭의 `Output` 창은 열린 채로 남습니다. `Esc`를 눌러 결과를 보면서 편집하거나 `F12`로 완료된 출력 창을 닫으세요. 같은 파일에서 다시 실행하면 새 결과로 교체됩니다.

### PROGRESS 진행 상황

[백업 예제](sample/20_progress.tee)를 열고 `F7`로 실행하거나 `F8`로 디버깅하세요. 첫 `PROGRESS(value)` 호출부터 `Output` 제목 아래에 진행 상황이 나타납니다. 같은 스레드가 다시 호출하면 해당 행을 갱신합니다. 숫자는 백분율로 환산하지 않으며 문자열·객체도 `PRINT`와 같은 형식으로 표시합니다.

```text
Progress  main  Files copied: 5
          T2  photos  { "done": 2, "of": 6 }
          T3  notes  { "done": 3, "of": 4 }
```

- **탑레벨**에서 보고한 값은 `main` 행에 고정됩니다. 워커들의 합계나 평균이 필요하면 스크립트의 `monitor`에서 계산하세요.
- **워커**는 스레드 ID와 작업 키별로 구분합니다. 중첩된 `multi`에서 작업 키가 같아도 별개로 표시합니다. 실행 중인 워커가 먼저 나오고 종료된 워커는 최근 64개까지 마지막 값과 `[ended]` 표시가 남습니다. 이 표시는 성공 여부와 무관합니다.
- **monitor**의 `PROGRESS`는 그 `multi`를 실행한 스레드의 행을 갱신합니다. 예제에서는 `main`, 워커 안에 있는 `multi`에서는 그 워커입니다.

진행 영역은 출력 본문의 절반까지만 사용합니다. 진행 영역 위에서 휠을 굴리거나 출력 창에 포커스를 두고 `[`·`]`로 워커 목록을 이동하세요. 긴 값은 한 줄로 줄여 표시합니다. 마지막 값은 다시 실행하거나 출력 창을 닫을 때까지 남습니다. 진행 값은 출력 로그나 복사한 텍스트, JSON 결과에 섞이지 않습니다.

내장 엔진과 진행 이벤트를 지원하는 외부 ProperTee DAP에서 동작합니다. 외부 런타임의 `--result-only`처럼 CLI로 직접 실행하는 경우에는 진행 이벤트가 전달되지 않습니다.

### 실행 옵션과 출력

**실행 인자** — `Ctrl+F7`은 실행 인자, `Ctrl+F8`은 디버그 인자 입력란을 엽니다. 예를 들어 `--input "검사 결과.png" 3`을 입력하고 `Enter`를 누르면 스크립트의 `_ARGS`는 `["--input", "검사 결과.png", "3"]`입니다. 공백이 있거나 `#`로 시작하는 값은 따옴표로 묶고, 빈 문자열 하나는 `""`로 입력하세요. 빈 입력란에서 시작하면 인자 없이 실행합니다.

**ProperTee 옵션** — `Tab`·`Shift+Tab`으로 인자, 두 체크박스, `-p JSON` 사이를 이동합니다. 체크박스는 `Space` 또는 클릭으로 켜고 끕니다. 외부 런타임의 일반 실행은 세 옵션을 모두 지원합니다. 외부 디버깅에서는 `--result-only`를 해제하세요.

`propertee2 --help`의 `--dap` 설명에 `--show-shell`이 표시되는 런타임에서는 `Ctrl+F7`과 `Ctrl+F8` 모두 실시간 셸 출력과 종료 후 Evaluate를 함께 사용할 수 있습니다. Flatcode가 서버를 시작할 때 `--show-shell`을 전달합니다. 이 기능이 없는 이전 런타임에서는 일반 실행 시 셸 출력을 유지하고, 디버깅 시 옵션을 해제하거나 런타임을 업데이트하라는 안내를 표시합니다.

| 옵션 | 실행·디버그에서의 동작 |
| --- | --- |
| `--show-shell` | `SHELL` 명령의 표준 출력과 표준 오류를 실행 중에 `Output`의 `[stderr]` 줄로 표시합니다. 스크립트는 명령의 반환값도 받습니다. |
| `--result-only` | `PRINT` 출력을 숨기고 최상위 `return` 값, 전역 `result`, 빈 객체 `{}` 순으로 최종 결과를 JSON 한 줄로 표시합니다. 오류와 셸 진단은 계속 표시합니다. |
| `-p JSON` | `{"env":"dev","count":3}`처럼 JSON 객체를 그대로 입력하세요. 스크립트에서 `::env`, `::count` 또는 `_PROPS`로 읽습니다. 비워 두면 기본 속성으로 실행합니다. |

`Run args`·`Debug args` 입력란에 쓴 `--show-shell` 같은 문자열은 스크립트 인자 `_ARGS`로 전달됩니다. `↑`·`↓` 또는 목록 클릭으로 이전 인자와 옵션 조합을 함께 불러와 수정할 수 있습니다. `Esc`는 입력을 취소합니다. 실행 중이거나 디버거가 멈춰 있을 때는 `Enter`를 눌러야 새 설정으로 다시 시작합니다. 실행과 디버깅, 모든 파일 탭이 최근 설정 50건을 공유합니다. 기록은 [세션과 같은 상태 폴더](#파일-탭)의 `run-args.history`에 저장합니다.

긴 실행·디버그 출력은 `Output` 창 너비에 맞춰 다음 화면 줄로 이어집니다. 창 크기를 바꾸면 이전 출력도 다시 줄바꿈되며, 복사할 때는 원래 줄바꿈만 포함합니다.

**오류 위치로 이동** — `Output`에서 줄·열 번호가 표시된 ProperTee 문법·로드·실행 오류를 클릭하면 해당 파일의 오류 위치로 커서가 이동합니다. 오류 줄에는 `!` 표시와 빨간 배경이 나타납니다. 색상을 사용하지 않으면 밑줄로 표시합니다. 긴 메시지는 줄바꿈된 부분을 클릭해도 됩니다. 가져온 모듈은 열려 있는 탭의 편집 내용을 유지하고, 열려 있지 않으면 새 탭에서 엽니다. 오류 메시지를 복사하려면 드래그하세요.

**출력 복사** — 실행·디버그의 `Output` 창에서 왼쪽 버튼으로 드래그하고 놓으면 강조된 텍스트가 시스템 클립보드와 편집기 클립보드에 복사됩니다. 버튼을 누른 채 휠을 돌리면 화면 밖의 줄까지 선택할 수 있습니다. 선택 중 새 로그가 들어와도 선택한 내용은 유지됩니다. 편집 화면에서 `Ctrl+V` 또는 vi 명령 모드의 `p`로 붙여넣으세요.

**텍스트 파일 열기** — `Output`에서 `/tmp/result.json`, `report.txt`, `logs/run.log` 같은 텍스트 파일 경로를 더블클릭하거나 `Ctrl+클릭` 또는 `Alt+클릭`하면 Flatcode 탭에서 열립니다. 이미 열린 파일은 미저장 내용과 커서 위치를 유지합니다. 상대 경로는 실행한 스크립트의 폴더를 기준으로 찾습니다. 공백이 있는 경로는 `"검사 결과.txt"`처럼 따옴표로 감싸서 출력하세요. 디버깅 중에는 원래 탭으로 돌아가서 디버깅을 계속할 수 있습니다.

**이미지 열기** — `Output`에 `저장 완료: /user/test/hello.png`가 표시되면 경로를 더블클릭하거나 `Ctrl+클릭` 또는 `Alt+클릭`해 flateyes로 여세요. 경로 전체를 드래그해 복사한 뒤 상태줄에 `Enter Open image`가 보일 때 `Enter`를 눌러도 됩니다. `m`은 `flateyes --multi`로 독립 창을 엽니다. 같은 X11 디스플레이에서 기본 열기는 기존 flateyes 창의 이미지를 교체하므로, 미저장 주석을 보존하거나 두 이미지를 나란히 볼 때는 `m`을 사용하세요.

한 줄에 경로가 여러 개면 해당 경로 위를 클릭하세요. 한글과 공백이 있는 이름은 `"/user/test/검사 결과 1.png"`처럼 따옴표로 출력하거나 정확한 경로만 드래그하면 됩니다. PNG, JPEG, TIFF, GIF, BMP, WebP 등 이미지 확장자를 가진 절대경로를 인식하며, 열 때 파일 존재 여부를 확인합니다. 이미지 디코딩은 뷰어가 담당합니다.

Flatcode는 실행 호스트의 `PATH`에서 `flateyes`를 찾아 현재 ETX 세션의 `DISPLAY`와 X11 인증 환경을 그대로 전달합니다. 포터블 번들이나 별도 설치를 사용하면 Flatcode 실행 전에 `export FLATCODE_IMAGE_VIEWER=/opt/flateyes-portable/flateyes`로 실행 파일 경로를 지정하세요. 뷰어는 백그라운드에서 실행되고, 파일이나 뷰어를 열 수 없으면 상태줄에 원인이 표시됩니다.

스레드 `a`가 `return STOP_THREAD("a", "취소")`로 자기 자신을 중지하면 `onstop` 처리기가 실행되고 스레드 상태는 `stopped`가 됩니다. 처리기의 `return`에서 다시 `KILL_THREAD("a", "강제 종료")`를 호출하면 스레드 결과에는 최초 중지 사유인 `"취소"`가 남습니다.

디버깅하려면 원하는 줄에서 `F9`로 중단점(`*`)을 설정하고 `F8`을 누르세요. 첫 문장에서 멈추며, `>`는 실행할 문장을 가리킵니다. 중단점에 멈추면 **Variables** 창에 지역·전역 변수, 호출 스택, 단계를 진행하며 반환된 값이 표시됩니다.

`test::hello()` 같은 모듈 함수 호출에서 `F11` 또는 `s`를 누르면 해당 모듈의 탭을 열고 실행할 줄로 이동합니다. 이미 열린 탭은 그대로 사용하며, 같은 세션의 **Variables**와 **Output**이 유지됩니다. `Shift+F11` 또는 `o`로 함수를 빠져나오면 호출자의 다음 문장으로 돌아갑니다. 모듈 탭에 저장하지 않은 변경이 있으면 시작 탭에 안내를 표시합니다. 이 경우 모듈을 저장한 뒤 디버깅을 다시 시작하세요.

가져온 모듈에도 중단점을 설정할 수 있습니다. 예를 들어 `main.tee`가 `math.tee`를 가져온다면, `math.tee` 탭에서 함수 본문의 실행할 줄에 `F9`를 누르세요. `main.tee` 탭에서 `F8`로 디버깅을 시작하고 `F8` 또는 `c`로 계속 실행하세요. 모듈의 중단점이나 `debug` 문에서 멈추면 해당 모듈 탭으로 자동 전환하고 실행 위치에 `>`를 표시합니다. 일시정지 중에도 모듈 탭에서 중단점을 추가하거나 해제할 수 있습니다. 모듈 코드를 수정했다면 저장한 뒤 디버깅을 다시 시작하세요.

`Variables`에서 변수 이름이나 값을 왼쪽 버튼으로 드래그한 뒤 놓으면 선택한 텍스트가 클립보드에 복사됩니다. 긴 값은 같은 줄의 오른쪽이나 왼쪽 가장자리에 포인터를 잠시 두면 가로로 스크롤하며 선택할 수 있습니다. 한 줄의 첫 칸에서 다음 줄의 첫 칸까지 선택하면 앞줄 전체와 줄바꿈이 복사됩니다. 드래그 중 휠로 다른 줄까지 선택하거나, `Ctrl+C`로 즉시 복사하거나, `Esc`로 취소할 수 있습니다.

`Variables`를 오른쪽에 두었을 때 편집기와 변수 창 사이의 세로 경계선(`│`)을 왼쪽으로 드래그하면 변수 창이 넓어지고, 오른쪽으로 드래그하면 에디터가 넓어집니다. 드래그 중 `Esc`로 취소할 수 있습니다. `Alt+Shift+←/→`는 경계선을 한 칸씩 옮깁니다. 지정한 폭은 다른 탭과 복원된 세션에도 적용됩니다.

| 실행 화면의 키 | 동작 |
| --- | --- |
| `e` | 일시정지 중이거나 정상 종료 후 Output에 포커스가 있을 때 Evaluate 입력창 열기 |
| `F8` 또는 `c` | 다음 중단점이나 `debug` 문까지 계속 |
| `F11` 또는 `s` | 함수 안으로 한 단계 진입 |
| `F10` 또는 `n` | 현재 문장을 실행하고 다음 문장에서 정지 |
| `Shift+F11` 또는 `o` | 현재 함수를 끝내고 호출자로 돌아가 정지 |
| 소스 클릭 또는 ↑·↓, 이어서 `F9` 또는 `b` | 고른 줄에 중단점 추가·해제 |
| `Tab` | `Output`과 `Variables` 전환. 변수 창이 오른쪽에 있으면 키보드 스크롤 대상만 전환 |
| 휠, `PgUp`·`PgDn` | 출력 또는 변수 창을 위아래로 스크롤 |
| ←·→ | Variables 창을 가로로 스크롤 |
| `F12` | 실행 중에는 스크립트 중지, 종료 후에는 출력 창 닫기 |
| `x` | 실행 창에 포커스가 있을 때 실행 중이거나 일시정지된 스크립트 중지 |
| `Alt+O` | 일반 실행 중 또는 종료 후 소스와 출력 창 사이에서 키보드 포커스 전환 |
| `Ctrl+C` | 선택한 텍스트 복사. 실행 창에 포커스가 있고 선택 영역이 없으면 스크립트 중지 |
| `Esc` | 일반 실행 중이나 종료 후 편집기로 복귀. 디버깅 중에는 세션 유지. 드래그 중에는 선택 취소 |

예를 들어 `x = 2`와 `PRINT(x)`를 두 줄에 입력한 뒤 `F8`과 `s`를 누르면 두 번째 줄에서 `x = 2`를 확인할 수 있습니다. `c`를 누르면 출력 창에 `2`가 나타납니다. vi 명령으로는 `:run`, `:debug`, `:break`를 사용할 수 있습니다.

외부 실행·검사·디버깅에는 현재 버퍼의 비공개 임시 사본을 전달합니다. 원본은 저장하지 않으며, 디버거에서 사본의 중단점과 줄 번호는 편집 중인 문서에 대응합니다. `import`의 기준 디렉터리는 편집 중인 파일의 상위 디렉터리이며, 이름 없는 문서에서는 현재 작업 디렉터리입니다. 가져온 모듈 안에서 멈추면 모듈 경로와 위치를 표시합니다. 출력 기록은 최근 1,000줄을 유지합니다.

### 일시정지 중과 실행 종료 후 식 평가

`e`를 누르고 `x * 3`처럼 한 줄짜리 식을 입력한 뒤 `Enter`를 누르세요. 현재 실행 위치에서 식을 평가하고 **Output** 탭으로 전환해 입력과 결과를 표시합니다. 위 예제에서는 `=> 6`이 나옵니다. 오류가 나도 같은 위치에서 다시 입력할 수 있습니다. 가져온 모듈의 함수 안에서도 지역 변수를 사용할 수 있으며, 함수에서 전역 변수는 `::x`처럼 참조합니다.

`x = 10`처럼 대입하면 **Variables**가 갱신되고 이후 실행에도 바뀐 값이 사용됩니다. 함수 호출도 실제로 실행됩니다. ↑·↓로 이번 디버깅 세션의 최근 입력 50개를 불러올 수 있습니다. `Esc`로 입력창을 닫으면 일시정지 상태로 돌아갑니다. `F12`는 평가 중에도 디버깅을 종료합니다.

`F7` 실행이나 `F8` 디버깅이 정상 종료되면 **Output**에서 `e`로 마지막 전역 변수, 사용자 함수, 가져온 모듈을 사용할 수 있습니다. 이미 반환한 함수의 지역 변수는 남지 않습니다. 스크립트는 다시 실행하지 않습니다. `Esc`로 입력창을 닫은 뒤 `Tab`으로 **Output**과 **Variables**를 전환할 수 있습니다. `Esc`를 한 번 더 누르면 편집으로 돌아갑니다. `Alt+O`로 같은 실행 결과에 다시 접근할 수 있습니다. `F12`로 Output을 닫거나 탭을 닫거나 다시 실행하면 이전 세션이 해제됩니다.

외부 ProperTee는 `--dap`로 실행한 임시 사본의 종료 지점에서 대기합니다. 원본 파일은 바뀌지 않습니다. 외부 런타임에서 `--result-only`를 사용하거나, 디버거가 선택한 옵션을 지원하지 않거나, 내장 파서가 종료 지점을 판별할 수 없으면 종료 후 평가를 사용할 수 없습니다. 오류나 강제 중지로 끝난 실행도 마찬가지입니다.

## vi 모드

Flatcode는 Reedline으로 vi 키를 해석합니다. 편집은 같은 문서 버퍼에 적용되므로 마우스로 고른 텍스트와 vi로 복사한 텍스트를 같은 클립보드에서 꺼내 쓸 수 있습니다.

| 입력 | 동작 |
| --- | --- |
| `dw`, `yw`, `cw` | 커서에서 단어를 삭제·복사·변경합니다. `d2w`는 두 단어를 한 번에 삭제합니다. |
| `ciw`, `ci"`, `di(` | 현재 단어를 바꾸거나 따옴표·괄호 안의 내용만 바꾸거나 삭제합니다. |
| `f문자`, `t문자` | 현재 줄에서 해당 문자 또는 그 직전으로 이동합니다. `;`는 같은 방향, `,`는 반대 방향으로 반복합니다. |
| `v` → 이동 → `y`, `d`, `c` | 커서 아래 글자부터 양 끝을 포함해 선택한 뒤 복사·삭제·변경합니다. `Esc`로 선택을 취소합니다. |
| `p`, `P` | 복사한 글자를 커서 뒤·앞에 붙입니다. 줄 단위 복사는 현재 줄 아래·위에 붙입니다. |

`h j k l`, `w b`, `0 ^ $`, `gg G`로 이동합니다. `i a I A`로 입력을 시작하고 `o O`로 아래·위에 줄을 엽니다. `Esc`는 명령 모드로 돌아갑니다. `x dd`로 삭제하고 `yy p`로 줄을 복사해 붙여넣습니다. `u`와 `Ctrl+R`은 실행 취소와 다시 실행, `/`와 `n N`은 찾기와 결과 이동입니다. `:w`, `:w 경로`, `:e 경로`, `:wq`, `:q`, `:q!`, `:format`을 지원합니다.

명령 모드에서 숫자를 먼저 입력하면 이동 거리나 반복 횟수를 지정할 수 있습니다. 입력 중인 명령은 하단에 표시되며 `Esc`로 취소합니다.

| 입력 | 동작 |
| --- | --- |
| `12dd`, `3yy` | 현재 줄부터 12줄 삭제 또는 3줄 복사. `p`로 블록 전체를 붙여넣고, `u` 한 번으로 삭제를 되돌립니다. |
| `12G`, `12gg` 또는 `12` 입력 후 `Enter` | 12번째 줄로 이동합니다. 줄 번호가 문서 길이를 넘으면 마지막 줄로 이동합니다. |
| `5j`, `2w`, `4x` | 다섯 줄 아래로 이동, 두 단어 앞으로 이동, 현재 줄에서 네 글자 삭제 |
| `3p`, `2n`, `2u` | 세 번 붙여넣기, 다음 검색 결과로 두 번 이동, 편집 두 건 실행 취소 |

`2d3d`는 두 횟수를 곱해 6줄을 삭제합니다. 단독 `0`은 줄의 처음으로 이동하고, `10j`의 `0`은 횟수에 포함됩니다.

## 소스와 검증

`src/buffer.rs`는 문서와 편집 이력, `src/editor.rs`는 키와 명령, `src/screen.rs`는 화면, `src/file.rs`는 저장을 담당합니다. Reedline 명령은 `src/editor/vi.rs`에서 문서 편집으로 연결하고, vi 이동과 선택 범위는 `src/buffer/vi.rs`에서 계산합니다. 하단 터미널의 셸과 가상 터미널 처리는 `src/shell.rs`, 구문 강조와 자동완성은 `src/language.rs`, 편집용 렉서와 포매터는 `src/language/`, 런타임과 디버거 연동은 `src/execution.rs`에 있습니다.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked grapheme_edits
cargo build --locked
python3 tests/terminal.py
python3 -B tests/filetype.py target/debug/flatcode
python3 -B tests/encoding.py target/debug/flatcode
python3 -B tests/adapters.py target/debug/flatcode
python3 -B tests/lsp.py target/debug/flatcode
```

Windows에서는 `cargo test --locked --bin flatcode`로 테스트하세요. `cargo test --locked conpty_resizes`로 하단 터미널 명령 실행과 크기 변경만 검사할 수 있습니다. 위 Python 가상 터미널 테스트는 Linux와 macOS에서 실행하세요.

외부 런타임의 실행·디버깅·문법 검사는 `python3 -B tests/terminal.py target/debug/flatcode --runtime /경로/propertee2`로 확인하세요.

`python3 -B tests/progress.py target/debug/flatcode /경로/propertee2`는 내장 엔진과 외부 Rust 0.11.0에서 실행·디버깅 중 진행 표시, 워커 스크롤, 로그 복사와 재실행 초기화를 검증합니다.

`python3 -B tests/nested_imports.py target/debug/flatcode /경로/propertee2`는 v0.47.0 중첩 import의 경로 탐색, 자동완성, 오류 진단, 실행과 디버깅을 확인합니다. 외부 런타임 경로를 생략하면 내장 엔진만 검사합니다.

ProperTee Rust 0.11.0 이상을 사용해 `python3 -B tests/propertee_lsp.py target/debug/flatcode /경로/propertee2`를 실행하면 실제 서버의 색상·진단·자동완성·매개변수 안내, 탭 간 모듈 갱신, 내장·외부 모드의 정의 이동과 Hover, 포맷팅, 구버전 호환을 확인할 수 있습니다. 확장 서버를 사용할 때 명령 끝에 `--extended`를 추가하면 미저장 모듈의 주석·매개변수·별칭 이동과 한국어 Hover도 검증합니다.

`cargo test`는 편집·저장 동작과 실제 런타임의 실행·디버깅을 검사합니다. `tests/terminal.py`는 빌드된 실행 파일에 가상 터미널로 키를 보내 편집과 디버깅, 셸 탐색과 명령 중단, 창 크기 변경, 종료 후 터미널 복원을 확인합니다.

`tests/adapters.py`는 설치된 인터프리터의 검사·실행과 셸 디버거, 모의 DAP 서버를 검증합니다. `tests/lsp.py`는 로컬 테스트 서버로 Python과 Bash의 진단과 자동완성, ProperTee의 정의 이동·Hover·포맷팅과 잘못된 응답 처리를 확인합니다.

`cargo test --locked --test x11_clipboard -- --ignored`는 전용 Xvfb 서버에서 한글·여러 줄·대용량 텍스트의 양방향 복사와 붙여넣기를 검사합니다. Flatcode의 `PATH`에서 복사 도구를 제외하고, 별도 클라이언트에는 `xclip`, `xsel` 또는 X Toolkit 개발 파일(Linux의 libXt, macOS의 XQuartz)을 사용합니다. Linux x86-64 배포 파일 자체를 검사할 때는 `xvfb-run -a python3 -B tests/terminal.py ./dist/flatcode-linux-x86_64-musl --x11`을 실행하세요.
