{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs:
    let
      forAllSystems =
        f:
        inputs.nixpkgs.lib.genAttrs [
          "x86_64-linux"
          "aarch64-darwin"
        ] (system: f inputs.nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          jujuba = pkgs.callPackage ./package.nix { };
        in
        {
          inherit jujuba;
          default = jujuba;
        }
      );

      devShells = forAllSystems (
        pkgs:
        let
          rustToolchain = inputs.rust-overlay.packages.${pkgs.stdenv.hostPlatform.system}.rust.override {
            extensions = [
              "rust-analyzer"
              "rust-src"
            ];
          };
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              rustToolchain
              tombi

              # The version of jj-lib in Cargo.toml must match this jj, so that jujuba can read the repositories
              # that jj writes.
              jujutsu

              # The reference that the tests of the semantic diff compare its output with.
              difftastic

              # Prepares the query data that lets the `jujuba-store` crate build without a database.
              sqlx-cli
            ];

            # The cc crate passes Apple targets as `arm64-apple-macosx`, and nixpkgs' clang wrapper warns that this
            # differs from its own `arm64-apple-darwin`, although both name the same platform.
            NIX_CC_WRAPPER_SUPPRESS_TARGET_WARNING = 1;
          };
        }
      );
    };
}
