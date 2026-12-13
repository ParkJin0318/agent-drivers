# @parkjin/agent-drivers

Claude Code·Antigravity(agy)·로컬 모델(OpenAI 호환 서버)을 한 연결 계약(`AgentConnection`)으로 띄우는 드라이버입니다. 세션 하나를 열고 프롬프트를 보내고 권한 요청에 답하고 도구 서버를 붙이는 일을 에이전트 종류와 상관없이 같은 모양으로 다룹니다.

- Claude Code 는 Agent SDK 없이 CLI 의 stream-json 통신으로 붙습니다
- agy 는 language server 와 대화 기록 DB 를 읽어 붙습니다
- 로컬 모델은 llama.cpp 같은 OpenAI 호환 서버에 붙고 도구 호출·스킬을 드라이버가 직접 돌립니다

## 설치

```sh
npm install @parkjin/agent-drivers zod
```

빌드 단계 없이 TypeScript 원본을 그대로 싣습니다. Bun 에서 돌립니다(`exports` 가 `.ts` 를 가리킵니다).

## 진입점

| 경로 | 내용 |
|---|---|
| `@parkjin/agent-drivers` | 에이전트 정의(`createAgents`), 세션(`AgentSession`), 단발 실행(`HeadlessRunner`), 권한 관문, 도구 서버 |
| `@parkjin/agent-drivers/protocol/<이름>` | UI 와 함께 쓰는 프로토콜 타입·순수 함수(`agent-protocol`, `history`, `session-panel` 등)와 번역 연결(`i18n`) |
| `@parkjin/agent-drivers/testing` | 테스트용 가짜 에이전트·MCP 호출 도우미 |
| `@parkjin/agent-drivers/coverage` | CLI 기능 대비 드라이버의 처리 장부, 앱이 맡은 줄 확인(`hostedProblems`) |
| `@parkjin/agent-drivers/locales/<언어>.json` | 드라이버 메시지 번역 |

## 번역

메시지는 영어 원문이 열쇠입니다. 기본은 영어이고 앱이 자기 번역기를 넣습니다.

```ts
import { setTranslator } from "@parkjin/agent-drivers/protocol/i18n";

setTranslator({ t, intlLocale });
```

앱의 번역 카탈로그에 `locales/ko.json` 을 함께 읽어 두면 드라이버 메시지도 번역됩니다.

## 앱이 넣는 값

드라이버는 자기를 쓰는 앱을 모릅니다. 앱마다 다른 값은 앱이 넣습니다.

| 값 | 넣는 곳 | 쓰이는 곳 |
|---|---|---|
| 앱 이름 | `setAppName("my-app")`(시작할 때 한 번) | Claude 의 `CLAUDE_AGENT_SDK_CLIENT_APP`, agy·MCP 의 `clientInfo`, agy 관문 훅 이름, agy 플러그인 표식(`.my-app-pack`) |
| 관문 훅 명령 | `wireSession({ gateCommand })`, `new HeadlessRunner({ gateCommand })` | 셸 훅으로 권한을 묻는 에이전트(agy)가 도구 호출마다 실행합니다. 에이전트 종류를 받아 명령 한 줄을 돌려주는 함수입니다 |
| 앱 몫 기준표 줄의 자리 | `hostedProblems(group, ledger[group], 앱의 줄, 앱 루트)` | 드라이버 기준표가 `hosted` 로 적은 항목을 앱이 어느 파일에서 하는지 적고 확인합니다 |

앱 이름을 바꾸면 전에 깐 agy 플러그인의 표식이 달라져 남의 플러그인으로 보입니다. 한 번 정한 이름은 그대로 씁니다.

## 개발

```sh
bun install
bun run typecheck && bun test
bun run census
```

`census` 는 이 머신에 깔린 Claude Code·agy 의 통신 항목을 조사표(`coverage/*-wire.json`)와 견줍니다. CLI 가 올라가면 `bun run census -- --write` 로 조사표를 갱신하고 장부(`coverage/claude.ts`, `coverage/agy.ts`)의 줄을 채웁니다.

## 배포

`package.json` 의 `version` 을 올려 커밋하고 `v<버전>` 태그를 push 하면 `.github/workflows/publish.yml` 이 검사 뒤 npm 에 올립니다(trusted publishing).

## License

MIT
