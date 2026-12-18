{
  lib,
  stdenv,
  rustPlatform,
  sqlite,
  gitMinimal,
}:

rustPlatform.buildRustPackage {
  pname = "jujuba";
  version = (lib.importTOML ./Cargo.toml).workspace.package.version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./crates
    ];
  };

  cargoHash = "sha256-4bv0DCrFiXElMC49U3/606OwV7Dna6PR5A4jnjhpMB0=";

  buildInputs = [ sqlite ];
  nativeCheckInputs = [ gitMinimal ];

  # The macOS build sandbox blocks the workspace watcher used by the tests.
  doCheck = !stdenv.hostPlatform.isDarwin;

  meta = {
    description = "Terminal app for reviewing changes in Jujutsu repositories";
    mainProgram = "jjb";
  };
}
