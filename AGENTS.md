# ff 작업 안내 (Codex, Claude 공용)

`ff`는 Rust로 만든 로컬 미디어 처리 CLI이자 라이브러리다. 목표는 FFmpeg 전체 대체가 아니라 **앱에 내장하기 쉬운, GPL 없는 영상 편집·변환 엔진**이다.

## 지금 하는 일

| 순서 | 작업 | 이슈 | 상태 |
|---|---|---|---|
| 1 | HEVC 압축률 추가 개선 중단 | #264 | 중단 결정 기록 완료 |
| 2 | 실제 파일로 `convert` 성공률 측정 | #277 | 도구와 공개 샘플 측정 완료. 실제 휴대폰·OBS 파일 필요 (사용자) |
| 3 | `convert` 입력 호환성: MOV 음성, 편집 목록, 음성 길이 차이, HEVC | #277 | 구현과 자체 검증 완료, 검토 대기 |
| 4 | 명령을 69개에서 19개로 정리하고 공개 API 축소 (24.0.0) | #278 | 사용자 승인 후 구현과 자체 검증 완료, 검토 대기. 이름이 바뀐 명령은 `docs/usage.ko.md` 끝의 표에 있다 |
| 5 | 여러 구간 편집 목록 지원 | #279 | 보류. 실제 파일에서 필요한지 먼저 확인 |
| 6 | 자막 자동 동기화 도구 `resubsync` (옛 이름 `subsnap`, `ff`와 분리된 독립 저장소) | #282 | https://github.com/Rasilica/resubsync 에 공개(MIT). v0.3.0 배포 완료(SMI, FFmpeg 없는 Opus 지원). 홍보 글 게시는 사용자가 결정 |
| 7 | `ff import`가 정상적인 23.976fps WebM을 거부하는 문제 | #284 | 수정과 자체 검증 완료, 검토 대기. 실제 WebM 20편 중 15편 → 17편 성공. MKV는 8편 모두 실패(소리 형식과 길이) |
| 8 | `resubsync`: Opus 음성을 FFmpeg 없이 읽기 | #288 | 완료, v0.3.0으로 배포. 검토 대기 |
| 9 | `ff import`: 실제 MKV 받아들이기 | #289 | 구현과 자체 검증 완료, 검토 대기. 영화 전체 길이 MKV 8편 모두 성공(이전 0편). 남은 제한은 #292(여러 음성 트랙과 다른 음성 형식), #293(HEVC 영상), #295(헤더 제거 압축)에 등록 |
| 10 | `ff thumbnail`: 가까운 키프레임부터 디코딩 | #290 | 구현과 자체 검증 완료, 검토 대기. 1080p 영상 1,200초 지점 31초 → 0.04초 |
| 11 | `ff import`: 프레임 간격이 불규칙한 영상 | #291 | 구현과 자체 검증 완료, 검토 대기. WebM 20편 모두 변환 가능. |
| 12 | `convert`: 시각이 흔들리는 영상의 화면 떨림 | #294 | 수정과 자체 검증 완료, 검토 대기. 599장 중 190장(`fps=30`은 199장) 누락 → 0장 |

`convert` 성공률(2026-12-22, 표본 37개): v23.0.0 3개(8%) → 현재 24개(65%). 거부 이유와 검증 결과는 #277 댓글에 있다.

작업을 시작하거나 끝낼 때 이 표와 해당 이슈를 함께 갱신한다. 이슈는 meshcode MCP의 `issue_get`, `issue_comment`, `issue_update`로 다룬다. 다른 세션이 `in_progress`로 맡은 이슈의 파일은 동시에 수정하지 않는다.

## 지켜야 할 조건

- 비공개 저장소 https://github.com/Rasilica/ff 에 올린다(MIT). 공개 전환은 사용자가 결정한다. 24.0.0에서 제거한 코드는 커밋 deb5337에 있다. v23.0.0 원본 사본과 실행 파일은 `target/baseline-23.0.0`에 있다(git에는 없음).
- 남아 있는 명령은 기존에 성공하던 입력에 대해 v23.0.0과 같은 바이트를 출력해야 한다. 예외: 프레임 간격이 일정하지 않은 입력에 `convert`의 `fps=`를 지정한 경우(2026-12-23 사용자 결정, #294).
- `convert`는 여러 형태의 입력(MP4, MOV, MKV, WebM)을 받아 고정 프레임률 H.264와 AAC-LC MP4로 정리하는 입구다. `edit`, `concat`, `compress` 등은 정리된 파일을 받는다고 가정하고 엄격하게 검사한다.

## 빌드와 검사

시스템에 `cargo`가 없으므로 저장소 안의 도구를 쓴다.

```sh
export CARGO_HOME="$PWD/.tools/cargo" RUSTUP_HOME="$PWD/.tools/rustup" PATH="$PWD/.tools/cargo/bin:$PATH"
cargo test --release --locked
cargo test --release --locked -- --include-ignored   # FFmpeg 필요
python3 examples/compat.py target/compat              # convert 성공률, FFmpeg 필요
```

## 코드 위치

- `src/main.rs`: 명령 19개와 옵션 해석
- `src/encode/convert.rs`: `convert`의 전체 흐름(MP4, MOV)
- `src/encode/container.rs`: `convert`의 MKV, WebM 처리와 `decode`, `extract`
- `src/compress.rs`, `src/compress/`: `compress`(HEVC). 이전의 `hevc-mp4 ... lean`
- `src/mp4/demux/timeline.rs`: 영상 표시 시각과 출력 프레임 배치
- `src/tonemap.rs`: HEVC 10비트, PQ, HLG를 8비트 SDR로 변환
- `src/mp4/demux/native.rs`: 음성 트랙, 편집 목록, 엄격한 입력 검사(`inspect`)
- `src/decode.rs`: 디코딩 진입점
- `src/audio.rs`: AAC 디코딩과 재인코딩
- `src/audio/import.rs`: MKV, WebM 음성(AC-3, E-AC-3, Opus, AAC)을 영상 시각에 맞춰 재인코딩
- `docs/usage.ko.md`: 사용자 문서
- `resubsync/`: 별도 git 저장소(github.com/Rasilica/resubsync)라서 `ff`의 `.gitignore`에 넣었다. 커밋은 이 폴더 안에서 한다. `ff` 코드를 쓰지 않는다. 이 폴더 안에서 `cargo test --release`를 실행하고(도구 경로는 `../.tools`), 측정은 `bench/compare.py`로 한다. 구간별 보정은 `src/split.rs`에 있고, 판정 기준(`src/align.rs`의 상수)을 바꾸면 #282 댓글의 무작위 시험을 다시 해야 한다. GPL인 `alass` 코드는 참고하지 않는다.
