# Periscope

A Windows tray app that shows what Windows keeps out of sight: at a glance whether the background apps on this PC are running and working, and lets you open, start or restart them.

## Why

Plex Media Server, Radarr, Sonarr, Bazarr and SABnzbd run in the background from boot, as Windows services or startup tasks in Task Scheduler. Background programs get no tray icon, so there is no quick way to see what is running.

## What it should do

1. Tray icon: green when everything watched is fine, orange when something runs but does not answer, red when something is down.
2. Watch list chosen by the user, not hardcoded: the app lists the services, scheduled tasks and running programs on the PC, and the user ticks the ones to watch. The choice is saved in a settings file.
3. Two checks per item: is it running, and, for items with a web address, does that address answer?
4. Menu per item: open its web page, start, restart. Services need administrator rights, so those actions show a Windows permission prompt.
5. A Windows notification when an item stops.

Later, optionally: details from the apps' own APIs, such as SABnzbd download speed, Radarr and Sonarr queues, or Bazarr's subtitle count.

## Stack

Not chosen yet. Options:

| Option | Fits because | Watch out |
| --- | --- | --- |
| C# with .NET, WinForms tray icon | Tray icon, menus and starting services and tasks are built into Windows' own tools. One small .exe | Plain look |
| Tauri (Rust plus a web page) | Small app, nicer settings window, runs on Mac and Linux too | Needs Rust and web tooling |
