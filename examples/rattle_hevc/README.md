# HEVC 단일 레이어 헤더 검증 실험

`src/lib.rs`는 [Rattle의 Rust 방언](https://github.com/anthropics/rattle/blob/main/rattle/tests/dialect/README.md)과 Rust에서 함께 쓰도록 작성한 참조 함수다. Rust에서는 테스트에만 포함된다. 제품 빌드에 Rattle 도구나 라이브러리가 필요하지 않다.

## 명세와 범위

두 헤더 바이트를 빅 엔디언 정수 `w`로 읽는다. 페이로드가 한 바이트 이상 있을 때, 다음 조건을 만족하는 정수 `k`, `t`가 존재하면 `Some(k)`, 그 외에는 `None`이 기대값이다.

```text
w = 512 × k + t
0 ≤ k < 64
1 ≤ t ≤ 7
```

상위 금지 비트는 0, 6비트 레이어 번호는 0이어야 한다. `k`는 NAL 유형이고 `t`는 temporal_id_plus1이다. 유형별 페이로드의 유효성은 검사하지 않는다. 나눗셈의 몫과 나머지가 유일하므로 허용하는 조합은 정확히 448개다.

| 헤더와 페이로드 (hex) | 기대 결과 | 이유 |
|---|---|---|
| `00 01 80` | 유형 0 | 최솟값 |
| `40 01 80` | 유형 32 | VPS 헤더 |
| `7e 07 80` | 유형 63 | 헤더 구조만 허용 |
| `80 01 80` | 거부 | 금지 비트 |
| `00 09 80` | 거부 | 레이어 1 |
| `00 00 80` | 거부 | 시간 식별자 필드 0 |
| `40 01` | 거부 | 페이로드 없음 |

## 확인한 것

```sh
cargo test --locked --lib all_single_layer_nal_headers_match_reference
```

이 테스트는 헤더 65,536개 각각에 대해 고정 페이로드 `80`을 붙인 경우와 헤더만 있는 경우를 검사한다. 실제 `src/mp4/demux/hevc.rs`의 `nal_header`가 참조 함수와 일치하고, 페이로드가 없으면 항상 실패해야 한다. 빈 입력과 한 바이트 입력도 별도로 확인한다.

## Rattle에서 남은 검증

macOS arm64에서는 Rust 테스트만 실행했다. [Rattle 빌드 안내](https://github.com/anthropics/rattle/tree/main/rattle#readme)에 맞는 x86-64 Linux 환경에서 이 디렉터리를 Rattle 워크스페이스의 `examples/ff_hevc`에 복사한 뒤 아래 명령으로 방언 호환성을 확인할 수 있다. 이 Bazel 대상은 아직 실행하지 않았다.

```sh
bazel build //examples/ff_hevc:hevc_header
```

방언 빌드가 통과해도 함수의 반환값이 명세와 일치한다는 증명은 남는다. [계약 작성 가이드](https://github.com/anthropics/rattle/blob/main/rattle/docs/GUIDE.md)에 따라 별도 `.rt` 함수에 종료 조건과 다음 두 사후 조건을 기술하는 것이 다음 단계다.

1. 반환값이 `Some(k)`일 필요충분조건은 위 식을 만족하는 `t`가 존재하는 것이다.
2. 반환값이 `None`일 필요충분조건은 위 식을 만족하는 `(k, t)`가 없는 것이다.

이 범위는 참조 함수에 한정된다. 실제 디코더, MP4 길이 필드, 메모리 사용량에 대한 증명은 포함하지 않는다.
