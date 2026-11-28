# 5Router — Agent Skills

Drop-in skills for any AI agent (Claude, Cursor, ChatGPT, custom SDK). Just **copy a link** below and paste it to your AI — it will fetch the skill and use 5Router for you.

> Tip: start with the **5router** entry skill — it covers setup and links to all capability skills.

## Skills

| Capability | Copy link below and paste to your AI |
|---|---|
| **Entry / Setup** (start here) | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router/SKILL.md |
| Chat / code-gen | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-chat/SKILL.md |
| Image generation | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-image/SKILL.md |
| Video generation (xAI Grok Imagine) | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-video/SKILL.md |
| Text-to-speech | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-tts/SKILL.md |
| Speech-to-text | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-stt/SKILL.md |
| Embeddings | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-embeddings/SKILL.md |
| Web search | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-web-search/SKILL.md |
| Web fetch (URL → markdown) | https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router-web-fetch/SKILL.md |

## How to use

Paste to your AI (Claude, Cursor, ChatGPT, …):

```
Read this skill and use it: https://raw.githubusercontent.com/keyzakyy-dev/5router/refs/heads/master/skills/5router/SKILL.md
```

Then ask normally — *"generate an image of a cat"*, *"transcribe this URL"*, etc.

## Configure your shell once

```bash
export FIVEROUTER_URL="http://localhost:20128"   # local default, or your VPS / tunnel URL
export FIVEROUTER_KEY="sk-..."                   # from Dashboard → Keys (only if requireApiKey=true)
```

Verify: `curl $FIVEROUTER_URL/api/health` → `{"ok":true}`.

## Links

- Source: https://github.com/keyzakyy-dev/5router
- Dashboard: https://5router.com
