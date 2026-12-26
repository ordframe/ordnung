# Coding-Standards

- Öffentliche Schnittstellen müssen mit bestehenden Aufrufern kompatibel bleiben.
- TypeScript und JavaScript: Fehler aus asynchronen Operationen behandeln oder weitergeben.
- Rust: Fehler bei externen Eingaben als Result zurückgeben. Keine Panics im Produktivpfad.
- PHP: Geldbeträge in ganzen Cent rechnen. Keine implizite Konvertierung von null zu 0.
