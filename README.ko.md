# NUEditor

[English](README.md) | 한국어

요즘은 AI 에이전트가 파일을 대신 읽는 일이 많습니다. 그래도 사람이 큰 CSV를 직접 열어 내용을 검토해야 하는 상황은 늘 생깁니다. NUEditor는 그럴 때 쓰는 도구입니다. GB 단위의 CSV 파일도 빠르게 열어 검색하고 필터하고 정렬할 수 있습니다.

가벼운 [EmEditor](https://www.emeditor.com/) 같은 프로그램이 필요해서 개인적으로 만들었습니다.

> **테스트 버전(v0.1.1)입니다.** Windows 10 환경에서 테스트했으며 macOS에서는 앱이 켜지는지만 확인했습니다. 문제를 발견하면 [Issues](https://github.com/Namuk-Ko/NUEditor/issues)에 알려 주세요.

![미국 특허 청구항을 "battery"로 필터하고 "electrode"를 검색한 화면](docs/screenshot.png)

화면의 파일은 미국 특허 119,384건이 666개 열로 정리된 [공개 청구항 테스트셋](https://huggingface.co/datasets/AI-Growth-Lab/patents_claims_1.5m_traim_test)입니다.

## 특징

- **큰 파일도 바로 열립니다.** 행 위치만 먼저 찾아 두고 화면에 보이는 부분만 불러옵니다. 4천만 행(2.7GB) 파일을 여는 데 0.29초 걸렸습니다([측정 조건](#속도)).
- **원본을 바꾸지 않습니다.** 저장하면 항상 새 파일이 만들어집니다.
- **파일을 인터넷으로 보내지 않습니다.** 모든 작업은 PC 안에서 이루어집니다.

## 다운로드

[Releases](https://github.com/Namuk-Ko/NUEditor/releases)에서 운영체제에 맞는 파일을 받습니다.

| 운영체제 | 파일 | 설치 방법 |
|---|---|---|
| Windows 10, 11 (64비트) | `NUEditor_x.y.z_x64-setup.exe` | 실행해서 설치 |
| Windows 무설치(포터블) | `NUEditor_x.y.z_x64-portable.zip` | 압축을 풀고 `NUEditor.exe` 실행 |
| macOS (Intel, Apple Silicon) | `NUEditor_x.y.z_universal.dmg` | 열어서 응용 프로그램 폴더로 드래그 |

무설치 버전에는 [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/)가 필요합니다. Windows 11에는 기본으로 있고 Windows 10에도 대부분 있습니다. 앱이 켜지지 않으면 설치 파일을 사용하세요.

코드 서명을 하지 않아서 처음 실행할 때 보안 경고가 나타납니다.

- Windows: "추가 정보"를 누른 뒤 "실행"을 누릅니다.
- macOS: 한 번 실행한 다음 시스템 설정의 "개인정보 보호 및 보안"에서 "그래도 열기"를 누릅니다.

## 기능

**열기**
- 여러 파일을 탭으로 열기 (창에 끌어다 놓기 가능)
- UTF-8과 CP949(EUC-KR) 인코딩, 구분자 자동 인식
- 구분자 선택(쉼표, 탭, 파이프, 세미콜론, 필크로우) 또는 직접 입력
- 구분자가 맞지 않아 보이면 알리고 알맞은 구분자 제안
- 따옴표 안에 쉼표나 줄바꿈이 있는 셀 처리

**찾아보기**
- 파일 전체 검색
- 포함, 정규식, 크기 비교로 필터
- 검색과 필터에서 대소문자 구분 여부 선택
- 일치한 글자 강조
- 숫자와 텍스트를 구분하는 정렬 (`1,500` 같은 값도 숫자로 처리)

**화면과 내보내기**
- 행과 열 고정, 열 숨기기, 순서 바꾸기, 너비 조절
- 셀이나 행 복사
- 한국어, 영어 화면 (운영체제 언어를 따르고, 상태 표시줄에서 바꿀 수 있음)
- 파일 전체 또는 필터, 정렬 결과를 다른 구분자나 인코딩(UTF-8, UTF-8 BOM, CP949)으로 저장

열 이름을 클릭하면 열이 선택됩니다. 오른쪽 버튼으로 클릭하면 정렬, 고정, 숨기기 메뉴가 열립니다.

### 단축키

macOS에서는 Ctrl 대신 Cmd를 쓸 수 있습니다.

| 키 | 동작 |
|---|---|
| Ctrl+O | 파일 열기 |
| Ctrl+S | 새 파일로 저장 |
| Ctrl+F | 검색창으로 이동 |
| F3, Shift+F3 | 다음 검색 결과, 이전 검색 결과 |
| Ctrl+L | 필터 입력창으로 이동 |
| Ctrl+G | 행 번호로 이동 |
| Ctrl+C | 선택한 셀 복사 |
| Ctrl+Shift+C | 선택한 행 복사 |
| Ctrl+Home, Ctrl+End | 첫 행, 마지막 행 |
| Ctrl+Tab | 다음 탭 |
| Ctrl+W | 탭 닫기 |
| Esc | 진행 중인 필터나 정렬 취소 |

## 속도

| 작업 | 4천만 행 × 6열 (2.7GB) | 200만 행 × 40열 (2.4GB) |
|---|---:|---:|
| 열기 | 0.29초 | 0.17초 |
| 전체 검색 | 0.08초 | 0.07초 |
| 필터 | 0.12\~0.60초 | 0.03\~0.08초 |
| 정렬 | 1.27\~3.41초 | 0.09\~0.79초 |

Ryzen 7 5800X3D, 메모리 64GB, NVMe SSD에서 측정했습니다. 파일이 이미 운영체제 캐시에 올라와 있을 때의 값이라 처음 여는 파일은 디스크 속도에 따라 더 걸립니다.

## 아직 없는 기능

- 셀 수정, 바꾸기
- 필터 조건 여러 개를 함께 걸기
- UTF-16 파일 열기

## 직접 빌드하기

[Rust](https://rustup.rs)와 [Node.js](https://nodejs.org) 22 이상이 필요합니다. 운영체제별 준비물은 [Tauri 문서](https://v2.tauri.app/start/prerequisites/)를 참고하세요.

```sh
npm ci
npx tauri dev      # 개발용 실행
npx tauri build    # 설치 파일 만들기
```

엔진 테스트는 `src-tauri` 폴더에서 `cargo test`로 실행합니다.

## 라이선스

[MIT](LICENSE)
