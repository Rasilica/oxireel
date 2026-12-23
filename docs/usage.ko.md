# ff 사용 안내

`ff`의 모든 명령은 FFmpeg 없이 동작한다. 기존 출력 파일은 덮어쓰지 않으며, 실패하면 만들다 만 출력 파일을 지운다. 인자 없이 `ff`를 실행하면 전체 명령과 옵션이 나온다.

## 먼저 convert로 정리하기

`convert`는 여러 형태의 원본을 고정 프레임률 H.264와 AAC-LC MP4로 바꾼다. 나머지 명령은 이렇게 정리된 파일을 받는다고 가정하고 입력을 엄격하게 검사하므로, 원본은 `convert`를 거친 뒤 사용한다. 원본을 바로 받는 명령은 `probe`, `thumbnail`, `flatten`, `remux`와 개발용 명령이다.

```sh
ff convert phone.mov clean.mp4
ff convert movie.mkv clean.mp4 qp=24
ff convert variable.mp4 fixed.mp4 fps=30 audio=1 hflip --progress
```

| 옵션 | 의미 | MKV·WebM |
|---|---|---|
| `mute` | 음성을 뺀다. | 지원 |
| `gray` | 흑백으로 바꾼다. | 지원 |
| `qp=0..51` | 화질을 정한다. 기본값은 26이고, 값이 작을수록 화질이 좋아지고 파일이 커진다. | 지원 |
| `bitrate=KBPS` | 화질 대신 평균 비트레이트를 정한다. `qp`와 함께 쓸 수 없다. | 지원 |
| `preset=fast\|balanced\|quality` | 느릴수록 더 작게 압축한다. 기본값은 `fast`다. | 지원 |
| `cabac` | 더 작게 압축하지만 느려진다. H.264 Main 프로파일을 사용한다. | 지원 |
| `--progress` | 처리한 프레임 수와 전체 프레임 수를 표준 오류에 표시한다. | 지원 |
| `cancel-file=PATH` | 이 파일이 생기면 변환을 중단한다. 취소 파일은 자동으로 지우지 않는다. | 지원 |
| `fps=1..120` | 출력 프레임률을 정한다. | 미지원 |
| `audio=INDEX` | 사용할 음성 트랙을 고른다. 영상 트랙을 빼고 0부터 센다. | 미지원 |
| `hflip` | 좌우를 뒤집는다. | 미지원 |
| `parallel` | 디코딩을 별도 스레드에서 실행한다. 메모리를 더 사용한다. | 미지원 |

### MP4와 MOV

- 영상은 H.264와 HEVC(8비트, 10비트) 4:2:0을 받는다. PQ와 HLG 영상은 BT.709 SDR로 톤 매핑한다. Dolby Vision 메타데이터는 사용하지 않는다. 영상 트랙은 하나여야 하며 자막과 메타데이터 트랙은 무시한다.
- 음성은 모노·스테레오 AAC-LC를 받는다. 음성이 영상과 동시에 시작하고 길이 차이가 출력 한 프레임 이내면 AAC 패킷을 그대로 복사한다. 그렇지 않으면 48kHz 스테레오 192kbps로 다시 인코딩하면서 빈 구간을 무음으로 채운다. 음성이 더 길면 마지막 그림을 음성이 끝날 때까지 유지한다.
- 편집 목록은 시작 지연과 한 구간 자르기를 지원하며, 잘라 낸 부분은 출력에 넣지 않는다. 두 구간 이상을 이어 붙인 편집 목록은 거부한다.
- 90도 단위의 회전 정보를 픽셀에 적용한다.
- 조각난 MP4는 직접 받지 않으므로 `flatten`을 먼저 실행한다.

### MKV와 WebM

- 영상은 H.264, VP8, VP9, AV1의 8비트 4:2:0을 받는다. HEVC, 10비트 영상, 중간에 해상도가 바뀌는 영상은 지원하지 않는다.
- 음성은 한 트랙만 지원하며 AAC-LC(모노·스테레오), AC-3, E-AC-3, Opus를 받는다. 시작과 길이가 영상과 맞는 AAC-LC는 그대로 복사하고, 나머지는 영상 시각에 맞춰 48kHz 스테레오 AAC로 다시 인코딩한다. 비트레이트는 Opus가 128kbps, 나머지가 192kbps다. 5.1채널은 저음 전용 채널을 빼고 스테레오로 섞는다.
- 지원하지 않는 음성은 영상 변환을 시작하기 전에 알린다. `mute`를 지정하면 영상만 가져온다.
- 자막과 첨부 파일은 가져오지 않는다.

### 프레임 간격이 일정하지 않은 영상

`fps`를 생략하면 프레임 간격의 중앙값에 가까운 일반적인 속도를 선택한다. 표시 시각이 3/4 프레임 넘게 어긋날 때만 프레임을 반복하거나 건너뛰므로, 시각이 조금씩 흔들려도 움직임이 떨리지 않는다.

## 편집

### edit: 자르기, 크기 변경, 회전, 색상

```sh
ff edit in.mp4 clip.mp4 400 1200 640 360
ff edit in.mp4 portrait.mp4 0 1000 360 640 crop=0,0,320,180 rotate=90 bicubic threads=4 brightness=8
```

인자는 시작과 종료 시각(밀리초), 출력 너비와 높이 순서다. 표시 시각이 시작 이상이고 종료 미만인 프레임을 선택한다. 너비와 높이는 각각 16~4096 사이의 짝수이고 총 8,294,400픽셀 이하여야 한다. 원본과 비율이 다르면 화면이 늘어난다.

옵션은 쓴 순서와 관계없이 크롭, 회전, 색상, 크기, 좌우 반전 순서로 적용한다.

| 옵션 | 의미 |
|---|---|
| `crop=X,Y,W,H` | 왼쪽 위 기준 좌표와 크기. 모두 짝수이고 원본 안에 있어야 한다. |
| `rotate=90` | 시계 방향 회전. 0, 90, 180, 270도를 지원한다. |
| `bilinear`, `bicubic` | 크기를 바꿀 때 쓰는 보간 방식. 생략하면 최근접 이웃이다. |
| `brightness=8` | 밝기 증감량 −255~255, 기본값 0 |
| `contrast=110`, `saturation=95` | 대비와 채도 0~300%, 기본값 100% |
| `hflip`, `gray` | 좌우 반전, 흑백 |
| `threads=4` | 보간에 사용할 스레드 1~8개, 기본값 1 |

음성은 선택한 구간에 맞춰 AAC 패킷을 복사한다. 재생 범위는 MP4 시간 정보로 지정하므로 경계 바깥의 소리가 파일 안에 조금 남을 수 있다. 민감한 음성을 완전히 삭제하는 용도로는 쓰지 않는다.

### concat: 이어 붙이기

```sh
ff concat joined.mp4 intro.mp4 main.mp4 ending.mp4
ff concat silent.mp4 a.mp4 b.mp4 mute
```

출력 경로를 먼저 쓰고 입력 2~64개를 재생 순서대로 나열한다. 해상도와 프레임률이 모두 같아야 한다. 음성이 없는 영상에는 무음을 넣는다. `mute`는 음성 트랙을 만들지 않으며, `bitrate=64..256`은 음성 비트레이트(기본값 192kbps)를 정한다.

### transition: 화면 전환으로 잇기

```sh
ff transition a.mp4 b.mp4 joined.mp4 500 fade
```

효과는 `fade`, `wipeleft`, `slideright` 중 하나다. 전환 시간은 밀리초로 최대 60초까지 지정하며 두 영상보다 각각 짧아야 한다. 두 영상은 해상도와 프레임률이 같고, 둘 다 음성이 있거나 둘 다 없어야 한다.

### subtitle: 자막을 화면에 넣기

```sh
ff subtitle in.mp4 ko.srt /System/Library/Fonts/AppleSDGothicNeo.ttc out.mp4 28
```

UTF-8로 저장한 SRT 파일과 글꼴 파일, 글자 크기(1~512픽셀)를 받아 화면 하단에 표시한다. 자동 줄바꿈, 시간이 겹치는 자막, 아랍어처럼 글자 모양이 이어지는 문자는 지원하지 않는다. 글꼴에 없는 글자나 화면보다 큰 자막은 오류로 처리한다.

### overlay: 로고 넣기

```sh
ff overlay in.mp4 logo.png out.mp4 8 8 96 75 400 1800
```

인자는 왼쪽 좌표, 위쪽 좌표, 너비(1~4096픽셀), 불투명도(0~100%), 시작과 종료 시각(밀리초) 순서다. 로고가 화면 밖으로 나가면 오류로 처리한다.

### audio-edit: 음량과 페이드

```sh
ff audio-edit in.mp4 soft.mp4 volume=50 fade-in=300 fade-out=500 bitrate=128
```

영상은 그대로 복사하고 음성만 다시 인코딩한다. 음량은 0~400%이며 크게 높이면 소리가 찌그러질 수 있다. `mute`는 음량 0과 같고 무음 트랙을 남긴다.

## 내보내기

### compress: HEVC로 파일 크기 줄이기

```sh
ff compress in.mp4 small.mp4
ff compress in.mp4 smaller.mp4 qp=32
```

`qp`는 0~51이고 기본값은 28이다. 값이 클수록 파일이 작아지고 화질이 낮아진다. 음성은 그대로 복사한다. 1280×720 이상이고 키프레임이 충분하면 여러 구간을 동시에 처리한다.

HEVC 결과물은 `edit` 같은 편집 명령에 바로 넣을 수 없으므로 편집을 모두 마친 뒤 마지막에 실행한다.

### webm: AV1과 Opus로 내보내기

```sh
ff webm in.mp4 out.webm 4
```

마지막 인자는 스레드 수(1~8, 기본값 1)다. 음성이 있으면 초당 약 192KB의 임시 디스크 공간이 필요하다.

### thumbnail: 한 장면 저장하기

```sh
ff thumbnail in.mp4 cover.jpg 1500 320
```

MP4와 MOV의 H.264, HEVC 영상에서 지정한 밀리초에 표시되는 그림을 PNG, JPEG, WebP, GIF로 저장한다. 너비를 생략하면 원본 크기로 저장한다. 색은 BT.601 제한 범위로 변환하므로 다른 색 공간의 영상에서는 색이 조금 달라질 수 있다.

### hls, dash: 스트리밍용으로 나누기

```sh
ff hls in.mp4 new-hls
ff dash in.mp4 new-dash
```

다시 인코딩하지 않고 새 폴더에 단일 화질 VOD를 만든다. 재생 목록은 `index.m3u8` 또는 `index.mpd`다. 2초가 지난 뒤 처음 나오는 키프레임에서 나누므로 키프레임 간격이 길면 조각도 길어진다.

## 확인과 복구

```sh
ff probe in.mkv                    # 트랙 정보와 길이를 JSON으로 출력
ff remux in.mp4 faststart.mp4      # 재생 정보를 파일 앞으로 옮김
ff flatten fragmented.mp4 out.mp4  # 조각난 MP4를 일반 MP4로 변환
```

셋 다 다시 인코딩하지 않는다. `flatten`은 원본의 편집 목록을 보존하지 않는다.

## 개발용 명령

```sh
ff decode in.mp4 frames.yuv 0              # 트랙 번호. 표시 순서의 8비트 YUV420p
ff encode frames.yuv out.mp4 320 180 25    # 너비, 높이, 프레임률
ff decode-audio in.mp4 out.pcm             # 48kHz 스테레오 16비트 리틀 엔디언 PCM
ff extract in.mp4 packet.bin 0 10          # 트랙 번호, 패킷 번호. 압축된 데이터 그대로
```

`decode`와 `extract`는 MKV와 WebM도 받는다. 번호는 모두 0부터 센다. `decode`는 편집 목록과 회전 정보를 적용하지 않는다.

## 공통 제한

- 트랙당 최대 100만 프레임, 압축된 프레임당 최대 16MiB까지 처리한다.
- 인코딩할 수 있는 크기는 각 변이 16~4096픽셀, 총 8,294,400픽셀(4K UHD)까지다.
- 암호화된 파일은 지원하지 않는다.

## Rust 라이브러리로 사용하기

```rust
let input = std::io::BufReader::new(std::fs::File::open("in.mov")?);
let output = std::io::BufWriter::new(std::fs::File::create_new("out.mp4")?);
ff::encode::convert(input, output, Default::default(), |_done, _total| Ok(()))?;
```

진행 콜백에서 오류를 반환하면 변환을 중단한다. 출력을 스트림으로 직접 넘긴 경우에는 호출한 쪽에서 만들다 만 출력을 지워야 한다.

`studio::Project`는 로고와 자막 같은 레이어 여러 개를 한 번에 합성한다. [합성 예제](../examples/compose.rs)를 다음과 같이 실행할 수 있다.

```sh
cargo run --release --example compose -- in.mp4 logo.png ko.srt font.ttf out.mp4
cargo doc --no-deps --open
```

Python, Node.js, C에서 `ff`를 호출하는 방법은 [bindings/README.md](../bindings/README.md)에 있다.

AV1, VP9, Opus가 필요 없으면 `--no-default-features`로 빌드해 의존성을 줄일 수 있다. 이때 `webm` 명령과 해당 형식의 입력은 사용할 수 없다.

## 23.0에서 바뀐 명령

| 23.0 | 24.0 |
|---|---|
| `import in.mkv out.mp4` | `convert in.mkv out.mp4` |
| `edit-native` | `edit` |
| `concat-av` | `concat` |
| `concat-native --mute out a b` | `concat out a b mute` |
| `hevc-mp4 in out 28 lean` | `compress in out qp=28` |
| `transcode`, `transcode-native`, `-i ...` | `convert` |

24.0의 `edit`는 23.0의 `edit`(흑백 변환)와 다른 명령이다. FFmpeg를 호출하던 명령, macOS 하드웨어 인코딩, GPU 필터, BMP와 WAV 처리, RTMP·SRT 송출, `batch`, `mix`, `lean`을 제외한 HEVC 프리셋은 제거했다.
