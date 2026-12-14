#!/usr/bin/env bash
# Install the pinned Linux amd64 checker from oasdiff.tgz in the working directory.
set -eu
echo '96365453163118e6503eb71742643d9ee67f91aedbaadd1a1ce9c6213e3b71c7  oasdiff.tgz' | sha256sum -c -
tar -xzf oasdiff.tgz oasdiff
