#!/bin/sh
read -r init
echo '{"id":1,"result":{}}'
read -r session
echo '{"id":2,"result":{"sessionId":"offline","configOptions":[{"id":"model","currentValue":"available","options":[{"value":"available"}]}]}}'
read -r prompt
