# Flatcode

Linux 터미널에서 ProperTee 스크립트를 편집하는 풀스크린 에디터입니다. UTF-8 파일을 열고 저장하며, 일반 입력 모드와 vi 방식의 명령·입력 모드를 제공합니다.

## 빌드와 실행

Rust 1.97 이상과 같은 상위 디렉터리에 있는 `../propertee-rust` 작업 트리가 필요합니다. Flatcode는 그 안의 `propertee-core` 토큰 분석기와 `propertee-cli`의 REPL 편집 모듈을 사용합니다. 다른 곳에서 빌드할 때는 `parser/pieces.rs`, `line_editor.rs`, `format.rs`가 포함된 작업 트리를 사용하세요.

```sh
cargo build --release --locked
./target/release/flatcode example.tee
./target/release/flatcode --vi example.tee
```

경로를 생략하면 빈 문서로 시작합니다. 새 경로는 처음 저장할 때 파일로 생성됩니다. 기본 입력 방식은 일반 모드이며, REPL과 같이 `PROPERTEE2_EDIT_MODE=vi`를 설정할 수 있습니다. 실행 인자 `--standard` 또는 `--vi`가 환경 설정보다 우선합니다.

다른 호스트에서 x86-64 Linux용 정적 실행 파일을 만들려면 다음 명령을 사용하세요.

```sh
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --locked --target x86_64-unknown-linux-musl
```

생성된 `target/x86_64-unknown-linux-musl/release/flatcode` 파일 하나를 Linux에 복사해 `./flatcode example.tee`로 실행할 수 있습니다.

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

복사와 잘라내기는 편집기 내부 클립보드를 사용합니다. 운영체제 클립보드의 여러 줄 텍스트는 일반 모드 또는 vi 입력 모드에서 터미널의 붙여넣기 키로 입력하세요.

## ProperTee 편집

키워드, 내장 함수, 숫자, 문자열, 주석을 구분해 표시합니다. `PRI` 뒤에서 `Tab`을 누르면 `PRINT`, `PRINTF`가 나타납니다. 후보가 하나면 즉시 적용되고, 여러 개면 방향키나 `Tab`으로 고른 뒤 `Enter`로 적용합니다. 현재 문서의 식별자도 후보에 포함됩니다.

`Enter`는 ProperTee 블록 깊이에 맞게 들여씁니다. `F4`는 REPL과 같은 포매터를 사용하며, 닫히지 않은 문자열 등으로 포맷할 수 없으면 해당 위치를 표시합니다. 포맷 결과는 한 번에 실행 취소할 수 있습니다.

## vi 모드

`h j k l`, `w b`, `0 ^ $`, `gg G`로 이동합니다. `i a I A`로 입력을 시작하고 `o O`로 아래·위에 줄을 엽니다. `Esc`는 명령 모드로 돌아갑니다. `x dd`로 삭제하고 `yy p`로 줄을 복사해 붙여넣습니다. `u`와 `Ctrl+R`은 실행 취소와 다시 실행, `/`와 `n N`은 찾기와 결과 이동입니다. `:w`, `:w 경로`, `:e 경로`, `:wq`, `:q`, `:q!`, `:format`을 지원합니다.

## 소스와 검증

`src/buffer.rs`는 문서와 편집 이력, `src/editor.rs`는 키와 명령, `src/screen.rs`는 화면, `src/file.rs`는 저장, `src/language.rs`는 ProperTee 연동을 담당합니다.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked grapheme_edits
cargo build --locked
python3 tests/terminal.py
```

`cargo test`는 편집 동작과 파일 보존을 검사합니다. 마지막 명령은 빌드된 실행 파일에 가상 터미널로 키를 보내 저장 결과와 종료 후 터미널 설정을 확인합니다.
