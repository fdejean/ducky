#!/bin/sh
read -r init
echo '{"id":1,"result":{"agentCapabilities":{"loadSession":true}}}'
read -r session
echo '{"id":2,"result":{"sessionId":"offline","configOptions":[{"id":"mode","currentValue":"build","options":[{"value":"build"},{"value":"plan"}]}]}}'
read -r mode
echo '{"id":3,"result":{"configOptions":[{"id":"mode","currentValue":"build","options":[{"value":"build"},{"value":"plan"}]}]}}'
read -r prompt
