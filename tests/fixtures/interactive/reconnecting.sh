#!/bin/sh
read -r init
echo '{"id":1,"result":{}}'
read -r notification
read -r thread
echo '{"id":2,"result":{"thread":{"id":"offline"}}}'
read -r turn
echo '{"id":3,"result":{}}'
echo '{"method":"error","params":{"error":{"message":"reconnecting"},"threadId":"offline","turnId":"t1","willRetry":true}}'
echo '{"method":"turn/completed","params":{"threadId":"offline","turn":{"id":"t1","items":[],"status":"completed"}}}'
