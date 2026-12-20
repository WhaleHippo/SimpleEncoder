# Simple Encoder

Rust와 Tauri 2로 만든 로컬 동영상 인코더입니다. 영상과 오디오를 앱 안에서 순수 Rust 크레이트로 처리합니다. FFmpeg나 FFprobe를 설치하거나 실행 시 추출할 필요가 없습니다.

## 실행

- **Windows x64**에서는 `dist/Simple-Encoder-Windows-x64.exe` 하나를 복사해 실행합니다. Tauri 화면에는 Microsoft Edge WebView2 런타임이 필요합니다.
- **Linux**에서는 GTK 3과 WebKitGTK 4.1이 설치된 환경에서 `target/release/simple-encoder`를 실행합니다.

## 사용법

1. **파일 선택**으로 하나 이상의 동영상을 선택하거나 창에 끌어다 놓습니다. **파일 추가**로 목록에 더 넣을 수 있습니다.
2. 기본 저장 위치는 각 원본과 같은 폴더입니다. **변경**을 누르면 한 파일은 저장할 이름과 경로를, 여러 파일은 공통 저장 폴더를 정할 수 있습니다.
3. **인코딩 시작**을 누르면 한 번에 최대 두 파일을 처리합니다. 파일별 진행률과 결과를 목록에서 확인할 수 있습니다. 한 파일에 오류가 생겨도 다음 파일을 계속 처리합니다.

기본 파일명은 `원본이름_encoded.mp4`입니다. 기존 파일이나 목록의 다른 출력과 이름이 겹치면 `_2`, `_3` 등을 붙입니다. 원본과 기존 파일은 덮어쓰지 않습니다. 변환 중에는 저장 폴더의 임시 파일을 사용합니다.

**인코딩 취소**는 진행 중인 작업과 대기 중인 작업을 모두 중단합니다. 완료한 파일은 그대로 보존합니다. 다시 시작하면 아직 완료하지 않은 동영상을 처음부터 인코딩합니다.

## 형식과 제한

| 항목 | 설정 |
| --- | --- |
| 출력 | MP4 |
| 비디오 | H.264, 균형 프리셋, 고정 QP 23, yuv420p |
| 오디오 | AAC-LC, 목표 160 kbps. 오디오 트랙이 없는 원본은 무음으로 유지 |

입력에서 비디오와 오디오를 한 트랙씩 사용합니다. 자막과 추가 트랙은 포함하지 않습니다. 원본 해상도와 회전 방향을 유지하며 가로나 세로가 홀수이면 한 픽셀을 채웁니다. MP4 인덱스가 미리 확보한 공간에 들어가면 파일 앞에 배치합니다.

- MP4, M4V, MOV는 일반적인 H.264 또는 HEVC 영상과 AAC-LC 오디오 조합을 대상으로 합니다. 조각화된 MP4, 일부 MOV 변형과 고비트 심도 영상은 지원하지 않을 수 있습니다.
- MKV와 WebM은 컨테이너 안의 코덱에 따라 지원 여부가 달라집니다. H.264와 AAC가 든 MKV, VP9과 Opus가 든 WebM, 무음 VP9 WebM을 확인했습니다.
- 영상은 Rumpeg 0.1.5, AAC 인코딩은 ruaac, 컨테이너 처리는 mp4와 matroska-demuxer를 사용합니다. 기존 FFmpeg 버전보다 입력 형식이 제한되며 AVI, WMV, MPEG-TS 등은 지원하지 않습니다. 균형 프리셋의 QP 23은 기존 libx264의 CRF 23과 화질, 용량, 처리 속도가 다를 수 있습니다.

## 릴리스 빌드와 테스트

Linux 또는 WSL에서 Rust stable과 Tauri 2용 GTK 3 및 WebKitGTK 4.1 개발 패키지를 준비합니다. UI는 빌드 시 `ui/`에서 직접 포함합니다.

```sh
./scripts/release.sh linux
./scripts/release.sh test
```

Windows x64 크로스빌드에는 LLVM 도구(Clang, llvm-rc), cargo-xwin, MSVC 대상이 필요합니다. cargo-xwin은 첫 실행에서 필요한 SDK를 준비합니다. 기존 MSVC sysroot를 쓰려면 cargo-xwin의 `XWIN_CROSS_COMPILER=clang` 및 `XWIN_MSVC_SYSROOT` 설정을 사용할 수 있습니다.

```sh
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
./scripts/release.sh windows
```

빌드가 성공하면 `dist/Simple-Encoder-Windows-x64.exe`가 생성됩니다. Windows 실행 연동이 활성화된 WSL에서는 다음 명령으로 Windows 릴리스 테스트를 실행합니다.

```sh
./scripts/release.sh test-windows
```

테스트는 `tests/fixtures/`에 포함된 1초짜리 합성 영상 두 개를 사용합니다. `av.mp4`는 H.264와 AAC 테스트용 영상이며 `silent.webm`은 무음 VP9 영상입니다. 테스트 실행에는 외부 인코더가 필요하지 않습니다.

빌드 및 테스트 로그는 프로젝트의 `logs/`에 남습니다. 앱 실행 로그는 Windows의 `%LOCALAPPDATA%\io.simpleencoder.desktop\logs\encoder.log`, Linux의 `$XDG_DATA_HOME/io.simpleencoder.desktop/logs/encoder.log`에 남습니다. Linux에서 XDG_DATA_HOME을 설정하지 않았다면 기본 경로는 `~/.local/share`입니다.
