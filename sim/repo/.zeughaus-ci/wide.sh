#!/bin/sh
# /// ci
# on = ["push main"]
# machine = "work-a-runner"
# ///
# One line of 400 columns, which the 500 columns of a job's terminal keep
# whole.
printf '%400s\n' '' | tr ' ' w
