#!/bin/sh
read -r init
echo '{"id":1,"result":{"agentCapabilities":{"loadSession":true}}}'
read -r session
printf '{"id":2,"result":{"modes":{"currentModeId":"%s","availableModes":[{"id":"%s"}]}}}\n' "$VIBE_DEFAULT_AGENT" "$VIBE_DEFAULT_AGENT"
read -r mode
echo '{"id":3,"result":{}}'
read -r prompt
printf '{"method":"session/update","params":{"sessionId":"offline","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"model %s agent %s"}}}}\n' "$VIBE_ACTIVE_MODEL" "$VIBE_DEFAULT_AGENT"
echo '{"id":4,"result":{"stopReason":"end_turn"}}'
