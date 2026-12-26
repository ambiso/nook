{
  description = "Nook: NixOS sandboxes managed by systemd, with the nk launcher";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    den.url = "github:denful/den";
  };

  outputs =
    {
      self,
      nixpkgs,
      home-manager,
      ...
    }@inputs:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: import nixpkgs { inherit system; };
    in
    {
      nixosModules.default = import ./nix/nixos.nix { inherit home-manager; };
      homeManagerModules.default = import ./nix/home-manager.nix { inherit home-manager; };
      overlays.default = final: _: { nook = final.callPackage ./. { }; };
      # Optional: sandboxes as den entities. A flake-parts module, imported
      # next to den's flakeModule. See docs/den.md.
      flakeModules.den = import ./nix/den { inherit self; };

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          nook = pkgs.callPackage ./. { };
          screenshot =
            pkgs.runCommand "nook-tui.png"
              {
                nativeBuildInputs = with pkgs; [
                  bubblewrap
                  dbus
                  feh
                  gnome-console
                  imagemagick
                  python3
                  xcompmgr
                  xdotool
                  xvfb-run
                ];
                FONTCONFIG_FILE = pkgs.makeFontsConf {
                  fontDirectories = with pkgs; [
                    adwaita-fonts
                    dejavu_fonts
                  ];
                };
              }
              ''
                export HOME="$TMPDIR/home" XDG_RUNTIME_DIR="$TMPDIR/runtime"
                mkdir -p "$HOME"
                mkdir -m 0700 "$XDG_RUNTIME_DIR"
                xvfb-run -a -s '-screen 0 1440x900x24 -nolisten tcp -dpi 96' \
                  dbus-run-session --config-file=${pkgs.dbus}/share/dbus-1/session.conf \
                  -- python3 ${./scripts/render-screenshot.py} \
                  ${self.packages.${system}.nook}/bin/.nk-wrapped "$out"
              '';
          arch-host = pkgs.runCommand "nook-arch-host" { } ''
            mkdir -p "$out/bin"
            ln -s ${self.packages.${system}.nook}/bin/nook-host-install "$out/bin/nook-host-install"
          '';
          default = self.packages.${system}.nook;
        }
      );
      apps = forAllSystems (system: {
        default = {
          type = "app";
          program = "${self.packages.${system}.nook}/bin/nk";
          meta = self.packages.${system}.nook.meta;
        };
      });
      checks = forAllSystems (
        system:
        import ./nix/den/checks.nix {
          inherit self nixpkgs home-manager;
          inherit (inputs) den;
          pkgs = pkgsFor system;
        }
        // {
          package = self.packages.${system}.nook;
          portal-chooser = (pkgsFor system).callPackage ./portal-chooser { };
          portal-routing =
            let
              pkgs = pkgsFor system;
              python = pkgs.python3.withPackages (p: [
                p.dbus-python
                p.pygobject3
              ]);
            in
            pkgs.runCommand "portal-routing"
              {
                nativeBuildInputs = [
                  pkgs.dbus
                  python
                  self.packages.${system}.nook
                ];
              }
              ''
                python3 ${./tests/portal-routing.py} nk
                python3 ${./tests/portal-routing.py} --ask nk
                python3 ${./tests/portal-routing.py} --links guest nk
                python3 ${./tests/portal-routing.py} --links ask nk
                touch "$out"
              '';
          module-identity = import ./tests/module-identity.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          sandbox-pkgs = import ./tests/sandbox-pkgs.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          sandbox-options = import ./tests/sandbox-options.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          arch-host-profile = import ./tests/arch-host-profile.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          arch-host-activation = import ./tests/arch-host-profile.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
            output = "activation";
          };
          arch-host-empty-activation = import ./tests/arch-host-profile.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
            enabled = false;
            output = "activation";
          };
          integration = import ./tests/sandbox-systemd.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          interactive-pty = import ./tests/interactive-pty.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          portal-uid-matched = import ./tests/portal-uid.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
          proxy-client-uid-matched = import ./tests/proxy-client-uid.nix {
            pkgs = pkgsFor system;
            inherit home-manager;
          };
        }
      );
      formatter = forAllSystems (system: (pkgsFor system).nixfmt);
      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          # Coverage-guided fuzzing (fuzz/, docs/development.md). cargo-fuzz
          # needs nightly compiler flags; RUSTC_BOOTSTRAP lets the pinned
          # stable compiler accept them, for cargo-fuzz's builds only, so the
          # shell's other builds still refuse nightly features.
          cargo-fuzz = pkgs.symlinkJoin {
            inherit (pkgs.cargo-fuzz) name meta;
            paths = [ pkgs.cargo-fuzz ];
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postBuild = ''
              wrapProgram $out/bin/cargo-fuzz --set RUSTC_BOOTSTRAP 1
            '';
          };
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              cargo-deny
              cargo-fuzz
              bubblewrap
              pkg-config
              dbus.dev
              systemd.dev
              dbus
              dconf
            ];
            # Pin the compiler as well as Cargo, even when the user's PATH also
            # contains rustup shims or a dependency has its own toolchain file.
            RUSTC = "${pkgs.rustc}/bin/rustc";
            RUSTDOC = "${pkgs.rustc}/bin/rustdoc";
          };
        }
      );
    };
}
