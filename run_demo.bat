@echo off
rem Opens Flash Health with sample drives (no admin needed) to preview the design.
cd /d "%~dp0"
cargo run --release -- --demo
