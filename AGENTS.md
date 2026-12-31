# NUEditor 작업 가이드

이 저장소에서 작업하는 Agent와 개발자가 먼저 읽는 문서입니다. 앱을 **사용**하는 Agent는 `docs/agent-guide.md`를 읽습니다.

## 1. 목적

NUEditor는 **사람이 대용량(GB 단위) CSV를 직접 열어 검토할 때** 쓰는 Windows, macOS 데스크톱 앱입니다. 가벼운 EmEditor 같은 프로그램이 필요해서 만든 개인 프로젝트입니다. Tauri 2, Rust, 프레임워크 없는 JavaScript로 만들었습니다.

무엇을 넣고 뺄지는 아래 기준으로 판단합니다.

1. **빠르다.** 수 GB 파일도 바로 열리고, 기능이 늘어도 느려지지 않습니다.
2. **안전하다.** 원본 파일을 바꾸지 않고, 데이터를 조용히 잃지 않습니다.
3. **밖으로 보내지 않는다.** 파일 내용은 PC를 벗어나지 않습니다.
4. **가볍다.** 읽고 검토하고 고치는 데 꼭 필요한 기능만 넣습니다. 행과 열의 추가, 삭제 같은 기본 편집까지입니다. GROUP BY 같은 집계는 DuckDB 같은 도구에 맡깁니다.

## 2. 만들 때 규칙

기능과 화면의 규칙은 `docs/design-rules.md`에 있습니다. 새 기능이 규칙과 맞지 않으면 기능을 바꾸거나 규칙 문서를 먼저 고칩니다.

### 구조

프론트엔드(`dist/`)가 Tauri command를 호출하고, 백엔드(`src-tauri/src/`)가 파일을 읽습니다. 프론트엔드는 번들러 없이 그대로 쓰입니다.

| 파일 | 역할 |
|---|---|
| `src-tauri/src/lib.rs` | Tauri command, 탭 상태, 취소와 진행률 |
| `doc.rs` | 열린 파일(`mmap`과 행 시작 오프셋 인덱스), 바뀐 행(메모리), 행 읽기, 검색 |
| `index.rs` | 행 시작 오프셋 인덱스 생성(따옴표 안의 줄바꿈 처리) |
| `parse.rs` | 행을 셀로 나누기, 구분자 인식 |
| `delimiter.rs` | 구분자가 파일과 맞는지 판단하고 추천 |
| `matcher.rs` | 문자열 매칭. 검색과 필터가 함께 씀 |
| `shape.rs` | 행과 열을 지우거나 추가한 뒤의 순서: 행 id와 지금 위치의 변환, 열 구성의 이력 |
| `view.rs` | 필터와 정렬. 결과는 원본 행 번호(`u32`) 목록 |
| `save.rs` | 구분자와 인코딩을 바꿔 새 파일로 저장 |
| `join.rs` | 키가 같은 다른 파일의 행을 찾아 열을 붙이고 새 파일로 저장 |
| `replace.rs` | 바꾸기: 셀 단위 치환, 바뀔 곳 세기, 셀 고치기, 여러 셀 쓰기(비우기, 붙여넣기), 되돌리기와 다시 실행 |
| `copy.rs` | 선택한 셀을 탭으로 구분한 글로 만들기(클립보드용) |
| `text.rs` | UTF-8, CP949 인코딩 감지(직접 고른 것이 우선)와 변환 |
| `dist/i18n.js` | 화면 문구 전체(한국어, 영어)와 `tr()` |
| `dist/cell.js` | 표 위의 셀 칸: 선택한 셀 표시, 표의 키 입력, 셀 고치기, 비우기, 붙여넣기, 칸 높이 |
| `dist/filter.js` | 필터 줄: 조건 추가와 삭제, 입력한 조건 읽기 |
| `dist/main.js` | 탭, 열기, 검색, 필터 실행, 오류 메시지, 단축키 |
| `dist/grid.js` | 그리드 렌더링(가상 스크롤), 틀 고정, 하이라이트 |
| `dist/select.js` | 셀, 행, 열 선택(마우스와 키보드) |
| `dist/menu.js` | 컨텍스트 메뉴, 복사, 열 이동과 숨기기 |
| `dist/shape.js` | 행과 열 추가와 삭제, 열 번호가 바뀔 때 너비, 순서, 필터 조건 맞추기 |
| `dist/outside.js` | 열어 둔 파일이 밖에서 바뀌었는지 확인하고 다시 열지 묻기 |
| `dist/save.js` | 저장 다이얼로그 |
| `dist/replace.js` | 바꾸기 다이얼로그, 되돌리기, 저장하지 않은 내용 확인 |
| `dist/join.js` | 조인 다이얼로그 |

**알아야 할 점**
- 파일을 메모리에 복사하지 않습니다. `mmap`(메모리 매핑 파일)으로 열고, 화면에 필요한 행만 읽습니다. 셀 전체를 `Vec`로 모으는 코드를 넣지 않습니다.
- 행은 주로 `Document::record`와 `full_record`로 읽지만, 검색(`RowTest`)과 정렬(`view::sort`)은 속도 때문에 파일 바이트를 직접 봅니다. 행 내용을 바꾸는 기능은 이 두 곳도 고쳐야 합니다.
- 백엔드 안에서는 행을 id로 부르고, 화면과는 문서에서의 위치로만 주고받습니다. id는 원본 행 번호이고, 추가한 행은 그 뒤 번호를 받습니다. 행을 지우거나 추가하면 위치는 바뀌고 id는 그대로입니다(`id_at`, `pos_of`). 행을 추가한 뒤에는 id 순서가 문서 순서와 다릅니다.
- 열을 지워도 저장된 바이트는 그대로 두고 읽을 때 뺍니다. 추가한 열은 읽을 때 빈 칸으로 넣습니다. 고친 행은 고칠 때의 열 구성(`Row::layout`)을 기억합니다. 되돌리기가 항상 마지막 것부터라서 가능한 방식입니다.
- 화면과 검색에서는 한 행을 1MiB까지만 읽습니다. 복사는 한 행 64MiB, 한 번에 32MiB까지이고, 저장은 한 행 256MiB가 한도입니다.
- 탭의 `epoch`은 필터나 정렬을 적용, 해제, 취소하거나 탭을 닫을 때마다 커집니다. 오래된 작업의 결과는 버립니다.
- `t.filters`와 `t.filterAny`는 입력창에 적힌 조건, `t.applied`는 실제로 적용된 조건입니다. 정렬처럼 다른 동작은 `t.applied`만 씁니다.
- 화면 문구는 코드에 직접 쓰지 않고 `i18n.js`에 키를 만들어 `tr("키")`로 씁니다. HTML의 고정 문구는 `data-t`, `data-t-title` 같은 속성으로 붙입니다. 두 언어에 같은 키와 같은 `{빈칸}`을 넣습니다.
- 백엔드 오류는 영어로 돌려주고 `main.js`의 `ERRORS`에서 문구 키로 바꿉니다. 새 오류를 만들면 여기와 `i18n.js`에 함께 추가합니다.

### 빌드와 실행

Rust와 Node.js 22 이상이 필요합니다.

```sh
npm ci
npx tauri dev                  # 개발용 실행
npx tauri build --no-bundle    # 실행 파일만 (src-tauri/target/release/nueditor.exe)
npx tauri build                # 설치 파일까지
```

### 확인

PR을 올리기 전에 바꾼 내용에 해당하는 확인을 모두 합니다.

**1. 백엔드** (`src-tauri`에서 실행)

```sh
cargo test --lib
cargo clippy --all-targets
```

**2. 실제 앱.** 테스트가 통과해도 화면은 틀릴 수 있으니 앱을 켜서 바꾼 기능을 직접 써 봅니다. Windows에서는 아래 환경 변수를 주고 `nueditor.exe`를 켜면 `http://127.0.0.1:9333`에서 Chrome DevTools Protocol로 조작하고 화면을 찍을 수 있습니다.

```
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333
```

**3. 결과 값.** 필터 행 수와 저장한 파일은 Python처럼 다른 도구로 따로 세어 비교합니다.

**4. 속도.** 백엔드의 읽기, 검색, 필터, 정렬을 고쳤으면 큰 파일로 전후를 잽니다(`src-tauri`에서 실행).

```sh
cargo run --release --example gen -- big.csv 40000000         # 테스트 파일 만들기
cargo run --release --example bench -- big.csv --view         # 시간 재기
```

**5. Mac.** Actions의 `Mac build`를 직접 실행합니다. 테스트, 서명, 앱이 켜지는지까지만 확인합니다.

`*.csv`는 커밋되지 않습니다. README 화면에 쓴 특허 데이터의 출처는 README에 있습니다.

## 3. 관리 방법

### 어디에 무엇이 있나

| 알고 싶은 것 | 볼 곳 |
|---|---|
| 할 일, 우선순위, 기능별 설계 | [GitHub Issues](https://github.com/Namuk-Ko/NUEditor/issues) (본문 첫 줄이 우선순위) |
| 어느 버전에 넣을지 | [Milestones](https://github.com/Namuk-Ko/NUEditor/milestones) (이슈 하나는 마일스톤 하나에만) |
| 기능과 화면이 지켜야 할 규칙 | `docs/design-rules.md` |
| 사용자에게 알린 기능, 속도, 아직 없는 기능 | `README.md`, `README.ko.md` |
| 앱을 쓰는 AI 에이전트에게 알린 조작법 | `docs/agent-guide.md` (앱에도 들어감) |
| 바꾼 이유와 검증 결과 | 머지된 PR 본문 |
| 공개한 버전과 파일 | [Releases](https://github.com/Namuk-Ko/NUEditor/releases) |

같은 내용을 두 곳에 적지 않습니다. 할 일은 이 문서가 아니라 Issues에 적습니다.

### 작업 순서

1. 맡은 이슈와 `docs/design-rules.md`를 읽습니다.
2. `main`에서 새 브랜치를 만듭니다. PR 하나에는 한 가지 변경만 담습니다.
3. 구현하고 위의 "확인"을 합니다.
4. 사용자에게 보이는 기능이 바뀌면 두 README를 함께 고칩니다. "아직 없는 기능" 목록도 확인합니다. 단축키, 메뉴 이름, 파일 여는 방법, 상태 표시줄 문구가 바뀌면 `docs/agent-guide.md`도 고칩니다.
5. PR 본문에 `Closes #이슈번호`와 실제로 확인한 결과를 적습니다.
6. 작업 중에 정한 것, 미룬 것, 새로 찾은 문제는 해당 이슈에 댓글로 남기거나 새 이슈로 만듭니다.

머지, 릴리스, 이미 공개한 파일의 교체는 저장소 주인이 요청할 때만 합니다.

커밋 메시지와 PR 제목은 `feat:`, `fix:`, `docs:`, `chore:`, `ci:`로 시작합니다. 코드 주석과 커밋 메시지는 영어, 화면 문구와 PR 본문은 한국어로 씁니다. `git add -A`는 쓰지 않고 파일을 지정해서 올립니다.

### 릴리스

PR을 머지할 때마다 릴리스하지 않습니다. 마일스톤에 넣은 이슈가 모두 닫히면 그 버전을 냅니다. 사용자가 바로 겪는 버그만 예외로, 패치 버전(`0.1.2`)을 따로 냅니다. 릴리스 브랜치는 만들지 않고 main의 커밋에 태그를 답니다. 이미 낸 버전을 고쳐야 하는데 main에 아직 내보내면 안 되는 변경이 있으면, 그때 태그에서 브랜치를 땁니다.

1. 버전을 `package.json`, `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`에서 함께 올리고, `package-lock.json`과 `Cargo.lock`도 맞춥니다. README에 적힌 버전도 고칩니다.
2. 의존성이 바뀌었으면 `src-tauri` 폴더에서 `node notices.mjs`로 `THIRD-PARTY-NOTICES.txt`(라이브러리 라이선스 고지)를 다시 만들어 커밋합니다. `cargo install cargo-about --features cli`가 필요합니다. 설치 파일과 dmg에는 빌드할 때 자동으로 들어갑니다.
3. Windows에서 `npx tauri build`로 `NUEditor_x.y.z_x64-setup.exe`를 만듭니다.
4. 포터블 zip은 자동으로 만들어지지 않습니다. 같은 빌드의 `nueditor.exe`를 `NUEditor.exe`로 바꿔 `LICENSE.txt`, `THIRD-PARTY-NOTICES.txt`, `agent-guide.md`와 함께 `NUEditor/` 폴더에 넣고 `NUEditor_x.y.z_x64-portable.zip`으로 묶습니다. Windows PowerShell의 `Compress-Archive`는 경로를 역슬래시로 저장해 다른 압축 해제 도구에서 깨질 수 있으니, Python `zipfile`처럼 `/`로 저장하는 도구를 씁니다.
5. `Mac build`를 실행해 `NUEditor-mac`에서 dmg를 받습니다.
6. 세 파일을 같은 커밋에서 만들었는지 확인하고 직접 실행해 봅니다.
7. 릴리스에 올린 뒤 다시 받아 해시가 같은지 확인합니다.

## 4. 정해 둔 것

| 결정 | 이유 |
|---|---|
| 코드 서명은 하지 않음 | 유료 인증서로 서명해도 평판(reputation)이 쌓일 때까지 SmartScreen 경고가 뜸. README에 여는 방법을 안내 |
| 설치 파일과 포터블 zip을 함께 올림 | 포터블은 가볍게 써 보기 좋고, 설치 파일은 WebView2가 없는 PC에서도 준비해 줌 |
| 앱은 하나만 켜짐. 다시 켜면 켜진 창에 파일을 넘김 | 탐색기에서 연 파일이 새 탭으로 모임 |
| Windows에서 Tauri의 `fileAssociations`를 쓰지 않고 `installer.nsh`로 등록 | `fileAssociations`는 CSV를 여는 기본 앱을 바꿔 버림. 연결 프로그램 목록에만 넣음 |
| 저장소 설명에 editor가 아니라 viewer라고 씀 | 아직 셀을 편집할 수 없음. 편집 기능이 생기면 설명과 Topics를 바꿈 |
| 이름은 `NUEditor`, 내부 이름은 `nueditor`와 `local.nueditor.app` | 내부 이름을 바꾸면 기존 설치와 이어지지 않음 |

## 5. 알려진 한계

- `"abc"def`처럼 닫는 따옴표 뒤에 글자가 붙은 셀은 "아무 셀이나" 필터와 검색이 이어진 부분(`cd`)을 찾지 못합니다. 열을 골라 필터하면 찾습니다.
- 정규식은 Rust `regex`를 쓰므로 lookaround(`(?=...)`, `(?<=...)`)와 backreference(`\1`)는 지원하지 않습니다.
- UTF-16 파일은 열 수 없습니다.
- 앱을 닫을 때 저장을 정리하는 시간이 5초를 넘으면 임시 파일이 남을 수 있습니다.

**아직 확인하지 못한 것**
- 실제 Mac에서 파일 열기, 필터, 저장
- Windows 11, WebView2가 없는 PC
