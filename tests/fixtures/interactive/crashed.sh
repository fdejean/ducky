#!/bin/sh
read -r request
echo 'authentication expired: sign in again' >&2
exit 17
