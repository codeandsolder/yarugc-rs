// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

/// Implement `Debug` for a generic view without requiring opaque child or callback types
/// to implement `Debug` themselves.
///
/// The `types` section reports type names, while `fields` reports the values of
/// selected configuration fields. Other fields are intentionally omitted.
///
/// ```
/// use yarugc_view_core::impl_view_debug;
/// struct Wrapper<V> { inner: V, disabled: bool }
/// impl_view_debug!(Wrapper<V> {
///     types { inner_type: V }
///     fields { disabled }
/// });
/// let wrapper = Wrapper { inner: || (), disabled: true };
/// assert!(format!("{wrapper:?}").contains("disabled: true"));
/// (wrapper.inner)();
/// ```
#[macro_export]
macro_rules! impl_view_debug {
    ($view:ident<$($generic:ident),+> {
        types { $($name:ident: $ty:ty),* $(,)? }
        fields { $($field:ident),* $(,)? }
    }) => {
        impl<$($generic),+> ::core::fmt::Debug for $view<$($generic),+> {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(stringify!($view))
                    $(.field(stringify!($name), &::core::any::type_name::<$ty>()))*
                    $(.field(stringify!($field), &self.$field))*
                    .finish_non_exhaustive()
            }
        }
    };
}
