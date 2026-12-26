# The host's desktop entries and commands for GUI sandboxes, above all those
# whose entry has another name than the application's own.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  application =
    name: entries:
    pkgs.runCommand "test-application-${name}" { } ''
      mkdir -p "$out/share/applications" "$out/share/icons/hicolor/scalable/apps"
      ${lib.concatStrings (
        lib.mapAttrsToList (file: text: ''
          cp ${pkgs.writeText "entry" text} "$out/share/applications/"${lib.escapeShellArg file}
        '') entries
      )}
      echo '<svg xmlns="http://www.w3.org/2000/svg"/>' > "$out/share/icons/hicolor/scalable/apps/${name}-icon.svg"
    '';
  browser = application "browser" {
    "browser.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Browser
      Name[de]=Netzbetrachter
      Exec=browser --name browser %U
      Icon=browser-icon
      Categories=Network;WebBrowser;
      MimeType=text/html;x-scheme-handler/https;
      StartupWMClass=browser
      Actions=new-window;

      [Desktop Action new-window]
      Name=New Window
      Exec=browser --new-window %U
    '';
    # Runs the same program, but browser.desktop has its name.
    "private.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Private Browser
      Exec=browser --private
    '';
  };
  # Like Alacritty, whose program is alacritty. The name needs quoting.
  terminal = application "terminal" {
    "My Terminal.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Terminal
      Exec="/opt/my tools/terminal" --quoted
      Icon=terminal-icon
      Categories=System;TerminalEmulator;
      StartupWMClass=Terminal
    '';
    # Only its action runs the terminal.
    "other.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Other
      Exec=other
      Actions=terminal;

      [Desktop Action terminal]
      Name=Terminal
      Exec=terminal
    '';
  };
  ambiguous = application "editor" (
    lib.genAttrs [ "one.desktop" "two.desktop" ] (_: ''
      [Desktop Entry]
      Type=Application
      Name=Editor
      Exec=editor
      Icon=editor-icon
    '')
  );
  sandbox = {
    gpu = false;
    audio = false;
    inheritAppearance = false;
  };
  home =
    (home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        (import ../nix/home-manager.nix { inherit home-manager; })
        {
          home.username = "alice";
          home.homeDirectory = "/home/alice";
          home.stateVersion = "26.05";
          programs.nook = {
            enable = true;
            sandboxes = lib.mapAttrs (_: extra: sandbox // extra) {
              web = {
                packages = [ browser ];
                guiEntryPoint = "/bin/browser";
              };
              work = {
                packages = [ browser ];
                guiEntryPoint = "/bin/browser";
                guiName = "browser-work";
                desktopNameSuffix = " (work)";
              };
              term = {
                packages = [ terminal ];
                guiEntryPoint = "/bin/terminal";
              };
              edit = {
                packages = [ ambiguous ];
                guiEntryPoint = "/bin/editor";
              };
              none = {
                packages = [ terminal ];
                guiEntryPoint = "/bin/missing";
              };
            };
          };
        }
      ];
    }).config;
  launchers = lib.findFirst (
    p: p.name == "nook-launchers"
  ) (throw "no nook-launchers") home.home.packages;
  inherit (home.programs.nook) sandboxes;

  basicEntry = name: ''
    [Desktop Entry]
    Categories=Utility
    Exec=${launchers}/bin/${name} %U
    Icon=application-x-executable
    Name=${name}
    Terminal=false
    Type=Application
    Version=1.5
    TryExec=${launchers}/bin/${name}
    DBusActivatable=false
  '';
  expectedEntries = {
    # Under its own name, the entry keeps its window class.
    "browser.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Browser
      Name[de]=Netzbetrachter
      Exec=${launchers}/bin/browser %U
      Icon=browser-icon
      Categories=Network;WebBrowser;
      MimeType=text/html;x-scheme-handler/https;
      StartupWMClass=browser

      TryExec=${launchers}/bin/browser
      DBusActivatable=false
    '';
    "browser-work.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Browser (work)
      Exec=${launchers}/bin/browser-work %U
      Icon=browser-icon
      Categories=Network;WebBrowser;
      MimeType=text/html;x-scheme-handler/https;

      TryExec=${launchers}/bin/browser-work
      DBusActivatable=false
    '';
    "terminal.desktop" = ''
      [Desktop Entry]
      Type=Application
      Name=Terminal
      Exec=${launchers}/bin/terminal %U
      Icon=terminal-icon
      Categories=System;TerminalEmulator;
      TryExec=${launchers}/bin/terminal
      DBusActivatable=false
    '';
    "editor.desktop" = basicEntry "editor";
    "missing.desktop" = basicEntry "missing";
  };
  # What each command runs in its sandbox.
  byEntry = name: id: "launch ${name} -- ${sandboxes.${name}._desktopLauncher} ${id}";
  byProgram =
    name: program:
    "launch ${name} -- ${
      sandboxes.${name}._applicationScope
    } /etc/profiles/per-user/alice/bin/${program}";
  expectedCommands = {
    browser = byEntry "web" "browser.desktop";
    browser-work = byEntry "work" "browser.desktop";
    terminal = byEntry "term" "My\\ Terminal.desktop";
    editor = byProgram "edit" "editor";
    missing = byProgram "none" "missing";
  };
in
pkgs.runCommand "launcher-entries" { } ''
  failed=
  # Without the version that desktop-file-edit adds.
  cp -r ${launchers}/share/applications entries
  chmod -R u+w entries
  sed -i '/^X-Desktop-File-Install-Version=/d' entries/*.desktop
  diff -ruB ${
    pkgs.linkFarm "expected-entries" (
      lib.mapAttrs (file: text: pkgs.writeText file text) expectedEntries
    )
  } entries || failed=1
  ${lib.concatStrings (
    lib.mapAttrsToList (command: expected: ''
      grep -oE 'launch [a-z]+ -- .*\.?' ${launchers}/bin/${command} | sed 's/ *"$@" *$//' > actual
      diff -u ${pkgs.writeText "expected-command" "${expected}\n"} actual || failed=1
    '') expectedCommands
  )}
  for icon in browser-icon terminal-icon; do
    [ -f "${launchers}/share/icons/hicolor/scalable/apps/$icon.svg" ] || failed=1
  done
  [ -z "$failed" ]
  touch $out
''
