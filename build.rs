//! Puts the icon and the manifest in the exe. The manifest gives message boxes the modern look.
const MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
</assembly>"#;

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    winresource::WindowsResource::new().set_icon("icon.ico").set_manifest(MANIFEST).compile().expect("Windows SDK is missing");
}
