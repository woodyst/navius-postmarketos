# Fixture canónico (versionado, no generado en cada `cargo test`)

`muestra-canonica.gpx` es la salida **literal** del escritor del diseñador:

```
cd route_designer
cargo run -q -p rd-core --example exporta_muestra -- \
    ../navius_postmaketos/tests/fixtures/muestra-canonica
```

…y se commitea tal cual (77 kB, 249 trkpts: arranque en frío con `navius:fix
ok="0"`, luego el fix válido). La prueba
`la_muestra_canonica_del_disenador_abre_sin_avisos` (`src/gps_reproductor.rs`)
lo lee de aquí y **falla si falta**: antes buscaba un `/tmp/muestra.gpx` que
generaba alguien a mano y, si no estaba, la prueba se saltaba sola y daba verde
sin comprobar nada (el contrato escritor→lector quedaba sin cubrir sin que
nadie lo notara).

No se edita a mano: si el contrato del Fichero cambia, se regenera con el
comando de arriba y se commitea el fichero nuevo (el `git diff` enseña qué
cambió en el contrato, que es justo lo que se quiere ver).
