# Flatcode

Linux 터미널에서 ProperTee 스크립트를 편집하는 풀스크린 에디터입니다. UTF-8 파일을 열고 저장하며, 일반 입력 모드와 vi 방식의 명령·입력 모드를 제공합니다.

## 빌드와 실행

x86-64 Linux에서는 저장소에 포함된 정적 실행 파일을 `./dist/flatcode example.tee`로 실행하세요.

소스에서 빌드하려면 Rust 1.97 이상과 같은 상위 디렉터리에 있는 `../propertee-rust` 작업 트리가 필요합니다. Flatcode는 `propertee-core`의 토큰 분석기·런타임·디버거와 `propertee-cli`의 편집 및 실행 모듈을 사용합니다. 다른 곳에서 빌드할 때는 `parser/pieces.rs`, `line_editor.rs`, `format.rs`가 포함된 작업 트리를 사용하세요.

```sh
cargo build --release --locked
./target/release/flatcode example.tee
./target/release/flatcode --vi example.tee
```

경로를 생략하면 빈 문서로 시작합니다. 새 경로는 처음 저장할 때 파일로 생성됩니다. 기본 입력 방식은 일반 모드이며, REPL과 같이 `PROPERTEE2_EDIT_MODE=vi`를 설정할 수 있습니다. 실행 인자 `--standard` 또는 `--vi`가 환경 설정보다 우선합니다.

x86-64 Linux용 배포 파일을 갱신하려면 다음 명령을 사용하세요.

```sh
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --locked --target x86_64-unknown-linux-musl
install -m 755 target/x86_64-unknown-linux-musl/release/flatcode dist/flatcode
```

## 편집 키

| 키 | 동작 |
| --- | --- |
| `F1`, `F2` | 키 도움말, 일반 모드와 vi 모드 전환 |
| `Ctrl+O`, `Ctrl+S`, `F6`, `Ctrl+Q` | 열기, 저장, 다른 이름으로 저장, 종료 |
| 방향키, `Home`, `End`, `PgUp`, `PgDn` | 커서 이동. `Shift`를 함께 누르면 범위 선택 |
| `Ctrl+C`, `Ctrl+X`, `Ctrl+V` | 선택 영역 복사·잘라내기·붙여넣기. 선택이 없으면 현재 줄을 복사하거나 잘라내기 |
| `Ctrl+Z`, `Ctrl+Y` | 실행 취소, 다시 실행 |
| `Ctrl+F`, `F3`, `Shift+F3` | 문자열 찾기, 다음 결과, 이전 결과 |
| `F5` | 문자열 모두 바꾸기. 찾을 문자열과 바꿀 문자열을 차례로 입력 |
| `Tab`, `Shift+Tab` | 단어 자동완성 또는 들여쓰기. 선택한 줄은 들여쓰기·내어쓰기 |
| `F4` 또는 `Alt+Shift+F` | 문서 전체 포맷 |
| `Ctrl+K` | 편집 중인 스크립트의 문법 검사 |
| `F7`, `F8`, `F9` | 스크립트 실행, 디버깅 시작·계속, 현재 줄 중단점 전환 |

복사와 잘라내기는 편집기 내부 클립보드를 사용합니다. 운영체제 클립보드의 여러 줄 텍스트는 일반 모드 또는 vi 입력 모드에서 터미널의 붙여넣기 키로 입력하세요.

## ProperTee 편집

키워드, 내장 함수, 숫자, 문자열, 주석을 구분해 표시합니다. `PRI` 뒤에서 `Tab`을 누르면 `PRINT`, `PRINTF`가 나타납니다. 후보가 하나면 즉시 적용되고, 여러 개면 방향키나 `Tab`으로 고른 뒤 `Enter`로 적용합니다. 현재 문서의 식별자도 후보에 포함됩니다.

`Enter`는 ProperTee 블록 깊이에 맞게 들여씁니다. `F4`는 REPL과 같은 포매터를 사용하며, 닫히지 않은 문자열 등으로 포맷할 수 없으면 해당 위치를 표시합니다. 포맷 결과는 한 번에 실행 취소할 수 있습니다.

`Ctrl+K`를 누르면 저장이나 실행 없이 현재 버퍼의 문법을 검사합니다. vi 명령 모드에서는 `:check`도 사용할 수 있습니다. 문법이 맞으면 하단에 `Syntax OK`가 나타납니다. 오류가 있으면 커서가 첫 오류 위치로 이동하고 하단에 줄·열 번호와 원인이 표시됩니다.

## 실행과 디버깅

`F7`은 **현재 편집 버퍼**를 새 ProperTee 런타임에서 실행합니다. 저장 전 수정과 이름 없는 문서도 실행할 수 있습니다. 아래쪽 출력 창에서 `PRINT` 출력, 진단 메시지, 최종 `Result`를 확인하세요. 오류에 현재 문서의 위치가 있으면 해당 줄에 `!`가 표시됩니다.

디버깅하려면 원하는 줄에서 `F9`로 중단점(`*`)을 설정하고 `F8`을 누르세요. 첫 문장에서 멈추며, `>`는 실행할 문장을 가리킵니다. **Variables** 창에는 지역·전역 변수, 호출 스택, 단계를 진행하며 반환된 값이 표시됩니다.

| 실행 화면의 키 | 동작 |
| --- | --- |
| `F8` 또는 `c` | 다음 중단점이나 `debug` 문까지 계속 |
| `F11` 또는 `s` | 함수 안으로 한 단계 진입 |
| `F10` 또는 `n` | 현재 문장을 실행하고 다음 문장에서 정지 |
| `Shift+F11` 또는 `o` | 현재 함수를 끝내고 호출자로 돌아가 정지 |
| ↑·↓와 `F9` 또는 `b` | 소스에서 줄을 골라 실행 중에도 중단점 추가·해제 |
| `Tab` | 일시정지 중 출력 창과 변수 창 전환 |
| `PgUp`·`PgDn`, ←·→ | 아래쪽 창을 세로·가로로 스크롤 |
| `F12`, `x`, `Ctrl+C` | 실행 중이거나 일시정지된 스크립트 중지 |
| `Esc` | 실행 중에는 중지 요청, 종료 후에는 편집 화면 복귀 |

예를 들어 `x = 2`와 `PRINT(x)`를 두 줄에 입력한 뒤 `F8`과 `s`를 누르면 두 번째 줄에서 `x = 2`를 확인할 수 있습니다. `c`를 누르면 출력 창에 `2`가 나타납니다. vi 명령으로는 `:run`, `:debug`, `:break`를 사용할 수 있습니다.

실행에는 내장 Rust 런타임과 CLI의 로컬 파일·셸 기능을 사용합니다. `import`의 기준 디렉터리는 편집 중인 파일의 상위 디렉터리이며, 이름 없는 문서에서는 현재 작업 디렉터리입니다. 가져온 모듈 안에서 멈추면 모듈 경로와 위치를 표시합니다. 출력 기록은 최근 1,000줄을 유지합니다.

## vi 모드

`h j k l`, `w b`, `0 ^ $`, `gg G`로 이동합니다. `i a I A`로 입력을 시작하고 `o O`로 아래·위에 줄을 엽니다. `Esc`는 명령 모드로 돌아갑니다. `x dd`로 삭제하고 `yy p`로 줄을 복사해 붙여넣습니다. `u`와 `Ctrl+R`은 실행 취소와 다시 실행, `/`와 `n N`은 찾기와 결과 이동입니다. `:w`, `:w 경로`, `:e 경로`, `:wq`, `:q`, `:q!`, `:format`을 지원합니다.

## 소스와 검증

`src/buffer.rs`는 문서와 편집 이력, `src/editor.rs`는 키와 명령, `src/screen.rs`는 화면, `src/file.rs`는 저장을 담당합니다. ProperTee 편집 기능은 `src/language.rs`, 런타임과 디버거 연동은 `src/execution.rs`에 있습니다.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked grapheme_edits
cargo build --locked
python3 tests/terminal.py
```

`cargo test`는 편집·저장 동작과 실제 런타임의 실행·디버깅을 검사합니다. 마지막 명령은 빌드된 실행 파일에 가상 터미널로 키를 보내 편집, 중단점, 단계 실행, 중지, 종료 후 터미널 설정을 확인합니다.
