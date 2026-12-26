{
  rustPlatform,
  pkg-config,
  gtk4,
  wrapGAppsHook4,
  cargo-deny,
  lib,
}:

rustPlatform.buildRustPackage {
  pname = "nk-portal-chooser";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook4
  ];
  buildInputs = [ gtk4 ];
  nativeCheckInputs = [ cargo-deny ];
  postCheck = ''
    cp ${../deny.toml} deny.toml
    cargo deny --offline --locked check licenses
  '';
}
