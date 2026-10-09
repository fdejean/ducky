#!/bin/sh
read -r init
echo '{"id":1,"result":{"agentCapabilities":{"loadSession":true}}}'
read -r load
echo '{"id":2,"result":{"configOptions":[{"id":"model","currentValue":"old-model","options":[{"value":"selected-alias"},{"value":"old-model"}]}]}}'
read -r model
printf '%s' "$model" > model-request.json
echo '{"id":3,"result":{"configOptions":[{"id":"model","currentValue":"selected-alias"}]}}'
read -r prompt
echo '{"id":4,"result":{"stopReason":"end_turn"}}'
