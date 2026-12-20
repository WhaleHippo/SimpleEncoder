# Simple Encoder

Rust와 Tauri 2로 만든 동영상 인코더입니다. 로컬에서 FFmpeg로 여러 동영상을 MP4로 변환합니다.

## 실행

- **Windows x64**에서 `dist/Simple-Encoder-Windows-x64.zip`을 모두 풀고 `Simple Encoder` 폴더의 `simple-encoder.exe`를 실행합니다. FFmpeg와 FFprobe를 같은 폴더에 두세요. Tauri 화면에는 Microsoft Edge WebView2 런타임이 필요합니다.
- **Linux**에서는 GTK 3, WebKitGTK 4.1과 FFmpeg가 설치된 환경에서 `target/release/simple-encoder`를 실행합니다.

앱 시작 시와 파일을 불러오거나 인코딩하기 전에 FFmpeg와 FFprobe를 실행할 수 있는지 확인합니다. 설치 안내 경고가 뜨면 표시된 도구를 확인하세요. Windows 배포 ZIP에는 두 도구가 모두 들어 있습니다. 직접 설치하는 경우 `ffmpeg`와 `ffprobe`가 있는 폴더를 PATH에 추가한 뒤 앱을 다시 시작하세요.

## 사용법

1. **파일 선택**으로 동영상 하나 이상을 선택하거나 창에 함께 끌어놓습니다. **파일 추가**로 더 넣거나 목록에서 개별 파일을 제거할 수 있습니다.
2. 기본 저장 위치는 각 원본과 같은 폴더의 `원본이름_encoded.mp4`입니다. **변경**을 누르면 한 파일은 저장할 경로와 이름을, 여러 파일은 공통 저장 폴더를 선택할 수 있습니다. 자동으로 정한 이름이 겹치면 번호를 붙입니다. 기존 파일은 덮어쓰지 않습니다.
3. **인코딩 시작**을 누르면 최대 두 파일을 동시에 처리합니다. 목록에서 각 파일의 진행률과 결과를 확인할 수 있습니다. 한 파일에 오류가 발생해도 나머지 작업은 계속됩니다.

**인코딩 취소**를 누르면 진행 중인 작업과 대기 중인 작업을 모두 중단합니다. 완료한 파일은 보존하며 다시 시작하면 미완료 영상만 처음부터 인코딩합니다.

## 출력

| 항목 | 고정값 |
| --- | --- |
| 컨테이너 | MP4, faststart |
| 비디오 | H.264 (libx264), CRF 23, medium, yuv420p |
| 오디오 | AAC 160 kbps. 입력이 무음이면 오디오 트랙 없음 |

기본 비디오 한 트랙과 기본 오디오 한 트랙을 사용합니다. 자막과 추가 트랙은 포함하지 않습니다. 영상의 가로 또는 세로가 홀수이면 해당 방향으로 한 픽셀을 채웁니다. 변환은 저장 폴더의 임시 파일에 진행되며 성공할 때만 결과 파일이 생깁니다.

## 릴리스 빌드와 테스트

Linux 또는 WSL에서 Rust stable과 Tauri 2용 GTK 3 및 WebKitGTK 4.1 개발 패키지를 준비합니다. UI는 빌드 시 `ui/`에서 직접 포함합니다. 실행과 테스트에 필요한 `ffmpeg`, `ffprobe`는 실행 파일 옆에서 먼저 찾고, 없으면 PATH에서 찾습니다. FFmpeg 빌드는 libx264와 AAC 인코더를 지원해야 합니다.

```sh
./scripts/release.sh linux
./scripts/release.sh test
```

Windows x64 크로스빌드에는 LLVM 도구(Clang, llvm-rc), cargo-xwin, MSVC 대상이 필요합니다. cargo-xwin은 첫 실행에서 필요한 SDK를 준비합니다. 기존 MSVC sysroot를 쓸 때는 cargo-xwin의 `XWIN_CROSS_COMPILER=clang` 및 `XWIN_MSVC_SYSROOT` 설정을 사용할 수 있습니다.

```sh
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
./scripts/release.sh windows
```

실행 파일은 `target/x86_64-pc-windows-msvc/release/simple-encoder.exe`에 생성됩니다. ZIP까지 만들려면 Python 3와 정적 Windows x64 FFmpeg 배포본을 사용합니다. `FFMPEG_WINDOWS_DIR`는 `bin/ffmpeg.exe`, `bin/ffprobe.exe`, `LICENSE`, `README.txt`가 들어 있는 배포본 최상위 폴더입니다.

```sh
FFMPEG_WINDOWS_DIR=/path/to/ffmpeg ./scripts/release.sh windows
```

Windows 실행 연동이 활성화된 WSL에서는 다음 명령으로 Windows 릴리스 테스트를 실행합니다. Windows 쪽 PATH에서도 FFmpeg와 FFprobe를 찾을 수 있어야 합니다.

```sh
./scripts/release.sh test-windows
```

빌드 및 테스트 로그는 프로젝트의 `logs/`에 남습니다. 앱 실행 로그는 Windows의 `%LOCALAPPDATA%\io.simpleencoder.desktop\logs\encoder.log`, Linux의 `$XDG_DATA_HOME/io.simpleencoder.desktop/logs/encoder.log`에 남습니다. Linux에서 XDG_DATA_HOME을 설정하지 않았다면 기본 경로는 `~/.local/share`입니다.
