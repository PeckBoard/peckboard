# Viewer Fixture

This document has a **relative** image, which loads through a media grant:

![Logo](images/logo.png)

And a remote image, which must never be requested:

![Remote picture](https://remote-images.example.invalid/picture.png)

## Notes

- Raw HTML is not rendered: <b data-fixture="raw-html">bold tag</b>
- `inline code` and a [remote link](https://example.invalid/page).

```rust
fn main() {}
```
