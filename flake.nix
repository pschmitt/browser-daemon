{
  description = "browser-daemon - remote Chromium and Firefox sessions with CDP multiplexing, virtual displays and mobile handoff";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    # Builds the dependencies in their own derivation, so CI caches and hosts
    # reuse them instead of recompiling every crate on each change.
    crane.url = "github:ipetkov/crane";
    # rbw ships the live view's vault (its browser-daemon-extension package).
    # Follows rbw's `main`; the update-flake-lock workflow bumps it daily.
    rbw = {
      url = "github:pschmitt/rbw";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.crane.follows = "crane";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      crane,
      rbw,
    }:
    let
      # Uncommitted builds report "<sha>-dirty".
      rev = self.rev or self.dirtyRev or null;
      # The module and the browsers it runs are Linux-only.
      eachSystem = flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          browser-daemon = pkgs.callPackage ./nix/package.nix {
            inherit rev;
            craneLib = crane.mkLib pkgs;
          };
          browser = import ./nix/browser.nix { inherit pkgs browser-daemon; };
          adblock = pkgs.callPackage ./nix/adblock.nix { };
          # The Python client (python/), for Home Assistant integrations and scripts.
          browser-daemon-client = pkgs.python3Packages.callPackage ./nix/python-client.nix { };
          # The Home Assistant integration, built against Home Assistant's Python.
          home-assistant-component = pkgs.callPackage ./nix/home-assistant-component.nix {
            browser-daemon-client = pkgs.home-assistant.python3Packages.callPackage ./nix/python-client.nix { };
          };
          docker = pkgs.callPackage ./nix/docker.nix {
            inherit browser-daemon;
            inherit (adblock) ublock-origin-lite ublock-origin-xpi;
          };
        in
        {
          packages = {
            default = browser-daemon;
            inherit browser-daemon browser-daemon-client docker;
            browser_daemon = home-assistant-component;
            inherit (browser) firefox-addon chromium-addon browser-native-host;
            inherit (adblock) ublock-origin-lite ublock-origin-xpi;
            # The live view's vault (an --extension-dir), from rbw.
            rbw-extension = rbw.packages.${system}.browser-daemon-extension;
          };

          apps.default = {
            type = "app";
            program = "${browser-daemon}/bin/browser-daemon";
          };

          # Builds the package (which runs the unit tests) and checks the Nix formatting.
          checks = {
            # The Python client's build runs its tests.
            inherit browser-daemon browser-daemon-client;
            nixfmt =
              pkgs.runCommand "browser-daemon-nixfmt"
                {
                  nativeBuildInputs = [ pkgs.nixfmt ];
                }
                ''
                  cd ${self}
                  nixfmt --check flake.nix nix/*.nix
                  touch $out
                '';
          };

          formatter = pkgs.nixfmt;

          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              chromium
              xorg-server
              curl
            ];
          };
        }
      );
    in
    eachSystem
    // {
      circus.consumerBuilds.nixos-config = {
        repository = "pschmitt/nixos-config";
        ref = "main";
        input = "browser-daemon";
        follows = [
          "nixpkgs"
          "flake-utils"
          "rbw"
        ];
        packages.aarch64-linux = [
          "browser-daemon"
          "browser-daemon-client"
          "browser-native-host"
          "chromium-addon"
        ];
      };

      # Expose both Linux architectures to Circus.
      hydraJobs = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: {
        # rbw builds its own extension; this output only re-exports it.
        packages = builtins.removeAttrs self.packages.${system} [ "rbw-extension" ];
        checks = self.checks.${system} or { };
      });

      overlays.default = final: prev: {
        # pkgs.home-assistant-custom-components.browser_daemon
        home-assistant-custom-components = prev.home-assistant-custom-components // {
          browser_daemon = final.callPackage ./nix/home-assistant-component.nix {
            browser-daemon-client = final.home-assistant.python3Packages.browser-daemon-client;
          };
        };
        browser-daemon = prev.callPackage ./nix/package.nix {
          inherit rev;
          craneLib = crane.mkLib prev;
        };
        # python3Packages.browser-daemon-client (any Python of the package set), for
        # Home Assistant integrations and scripts.
        pythonPackagesExtensions = prev.pythonPackagesExtensions or [ ] ++ [
          (pyFinal: _pyPrev: {
            browser-daemon-client = pyFinal.callPackage ./nix/python-client.nix { };
          })
        ];
      };

      # The flake's own package is the default, so the module needs no overlay
      # (and the binary knows its git revision).
      nixosModules.default =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/module.nix ];
          services.browser-daemon = {
            package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
            # The rbw vault in the live view.
            liveViewExtensions = lib.mkDefault [
              self.packages.${pkgs.stdenv.hostPlatform.system}.rbw-extension
            ];
          };
        };
      nixosModules.browser-daemon = self.nixosModules.default;

      # The local tab API's server (docs/local-api.md), for Home Manager.
      homeManagerModules.default =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/home-manager.nix ];
          services.browser-daemon-local.package =
            lib.mkDefault
              self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        };
      homeManagerModules.browser-daemon-local = self.homeManagerModules.default;
    };
}
