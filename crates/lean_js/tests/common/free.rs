//! For hosts without trusted types. `JsHost` has no defaults for them.

#[allow(unused_macros)]
macro_rules! no_trusted_types {
    () => {
        fn trusted_types(&mut self) -> lean_js::TrustedTypes {
            lean_js::TrustedTypes::Free
        }
        fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
            true
        }
        fn trusted_types_violated(&mut self, _: &str, _: &str) {}
        no_worker_types!();
    };
}

#[allow(unused_macros)]
macro_rules! no_worker_types {
    () => {
        fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<lean_js::TrustedTypes> {
            None
        }
        fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
        fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
            true
        }
    };
}
