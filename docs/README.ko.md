# oxireel

[English](../README.md) | 한국어

Rust로 만든 로컬 미디어 처리 CLI이자 라이브러리입니다. FFmpeg 전체를 대체하는 것이 아니라, **앱에 내장하기 쉽고 GPL 코드가 없는 영상 편집·변환 엔진**을 목표로 합니다.

개발 중인 프로젝트이며 명령과 Rust API는 바뀔 수 있습니다.

## 할 수 있는 일

| 작업 | 명령 |
|---|---|
| 휴대폰·카메라 영상, MKV, WebM을 표준 H.264/AAC MP4로 변환 | `oxireel convert in.mov out.mp4` |
| 1초부터 5초까지 자르고 크기 바꾸기 | `oxireel edit in.mp4 out.mp4 1000 5000 1280 720` |
| 영상 이어 붙이기 | `oxireel concat out.mp4 a.mp4 b.mp4` |
| 자막을 화면에 넣기 | `oxireel subtitle in.mp4 sub.srt font.ttf out.mp4 32` |
| 로고 넣기, 화면 전환, 음량 조절 | `oxireel overlay`, `oxireel transition`, `oxireel audio-edit` |
| HEVC로 파일 크기 줄이기 | `oxireel compress in.mp4 out.mp4` |
| AV1·Opus WebM으로 내보내기 | `oxireel webm in.mp4 out.webm` |
| 썸네일 만들기 | `oxireel thumbnail in.mp4 out.jpg 1500` |
| HLS·DASH로 나누기 | `oxireel hls in.mp4 new-dir` |

원본은 `convert`로 먼저 정리하는 것이 좋습니다. 나머지 명령은 정리된 MP4를 받는다고 가정하고 입력을 엄격하게 검사합니다. 기존 출력 파일은 덮어쓰지 않습니다.

모든 명령은 FFmpeg 없이 동작합니다. 전체 명령과 제한은 [사용 안내](usage.ko.md)에 있습니다.

## 설치

사용하는 컴퓨터에 맞는 파일을 내려받아 압축을 풀고 터미널에서 실행합니다.

- Mac: [Apple Silicon](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-aarch64-apple-darwin.tar.gz), [Intel](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-apple-darwin.tar.gz)
- Windows: [x86-64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-pc-windows-msvc.zip)
- Linux: [x86-64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-x86_64-unknown-linux-musl.tar.gz), [ARM64](https://github.com/Rasilica/oxireel/releases/latest/download/oxireel-aarch64-unknown-linux-musl.tar.gz)

실행 파일에 서명이 없어서 처음에는 시스템이 실행을 막을 수 있습니다. Mac에서는 압축을 푼 폴더에서 `xattr -d com.apple.quarantine oxireel`을 실행하고, Windows에서는 **추가 정보**와 **실행**을 차례로 누릅니다.

## 직접 빌드하기

Rust(1.100.1에서 확인), C 컴파일러, CMake가 필요합니다.

```sh
cargo build --release --locked
./target/release/oxireel --version
```

`--no-default-features`로 빌드하면 Rust만 있어도 됩니다. 이때 AV1, VP9, Opus와 `webm` 명령은 사용할 수 없습니다.

## 테스트

```sh
cargo test --release --locked
cargo test --release --locked -- --include-ignored   # FFmpeg 필요
```

FFmpeg가 필요 없는 테스트는 macOS, Windows, Linux에서 통과했습니다. FFmpeg로 결과를 대조하는 나머지 테스트는 Apple Silicon macOS에서만 실행했습니다.

## 라이선스

`oxireel`는 [MIT 라이선스](../LICENSE)로 배포합니다. 의존성에는 GPL로만 쓸 수 있는 코드가 없으며 대부분 MIT, Apache-2.0, BSD이고, 오디오 라이브러리 Symphonia는 MPL-2.0입니다. `vendor/nanocodec-encoder`는 BSD-3-Clause인 [nanocodec](https://github.com/cribbinsb/nanocodec)을 일부 수정한 사본입니다.

라이선스는 코드에만 적용됩니다. H.264, HEVC, AAC에는 특허가 있어서 제품으로 배포할 때 별도의 검토가 필요할 수 있습니다.

## AI로 만들었습니다

코드와 테스트, 이 문서는 AI 모델이 작성했습니다. 방향을 정하고 공개할 내용을 승인한 것은 사람입니다.
