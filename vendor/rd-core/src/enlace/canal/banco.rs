//! Banco de estados del fix (Story 2.7, D2).
//!
//! Cinco trazas cortas y deterministas —una por estado del AC, con el hueco
//! desdoblado en sus dos variantes— y **lo que hay que observar** en cada una.
//! No es un adorno del humo: vive en el core porque «qué significa este tramo»
//! es decisión del producto (AD-14), y porque así se puede probar aquí que la
//! tanda del hueco no tiene ni un tick dentro, que la congelada repite posición
//! al metro y que la degradada declara los metros que dice.
//!
//! Cada tanda es **autocontenida**: principio válido, el estado en el medio, y
//! un final válido. Un estado sin borde no es medible — no se ve entrar ni salir
//! nada — y además se parece poco a una tanda que Edu pueda recomponer.
//!
//! Los tiempos son de traza (`t_modelo_ms` desde 0). El que emite los traduce a
//! tiempo de pared sumando el anclaje y el colchón del contrato.

use super::streaming::Tick;

/// El ritmo del modelo: un tick cada 100 ms (FR-9). No es un ajuste del banco;
/// es el ritmo con el que el teléfono ya aprendió a esperar.
pub const PASO_MS: i64 = 100;

/// Velocidad declarada de las tandas, en km/h (14 m/s). Suficiente para que el
/// port tenga velocidad con la que entrar en cuenta muerta: `_activateDr` exige
/// más de 1 m/s, y un banco parado no mediría el túnel nunca.
pub const VELOCIDAD_KMH: f64 = 50.4;

/// Precisión de un receptor en condiciones buenas, en metros.
pub const ACC_BUENA_M: f64 = 4.0;

/// Precisión degradada: un receptor entre edificios. Es la que hace que el
/// círculo del mapa se vea y que el ajuste a ruta trabaje con holgura.
pub const ACC_MALA_M: f64 = 60.0;

/// Duración de los bordes válido de cada tanda, y de los tramos de estado.
pub const BORDE_MS: i64 = 6_000;
pub const TRAMO_VALIDO_MS: i64 = 12_000;
pub const TRAMO_DEGRADADO_MS: i64 = 12_000;
/// Ocho segundos sin emitir nada: más de los tres que tarda el vigilante de
/// silencio del port en dar por perdido el signal, menos que cualquier plazo del
/// canal, para que no se confunda un hueco de la traza con un problema de enlace.
/// Cuatro segundos de fix bueno entre el degradado y el hueco. No es un estado:
/// es lo que hace medible la entrada de la cuenta muerta en el hueco (Navius la
/// enciende también con la precisión mala y la suelta ~1,6 s después de volver un
/// fix bueno, así que con menos de eso el hueco empezaría con la cuenta puesta).
pub const TRAMO_REARME_MS: i64 = 4_000;
pub const TRAMO_HUECO_MS: i64 = 8_000;
pub const TRAMO_SIN_FIX_MS: i64 = 6_000;
pub const TRAMO_CONGELADO_MS: i64 = 12_000;

/// Los cinco estados del AC. `HuecoPuro` y `SinFix` son los dos mecanismos del
/// port: uno espera a que dejen de llegar ticks; el otro mira lo que dice un tick
/// que sí llega (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Estado {
    Valido,
    Degradado,
    HuecoPuro,
    SinFix,
    Congelado,
}

impl Estado {
    pub fn nombre(self) -> &'static str {
        match self {
            Estado::Valido => "valido",
            Estado::Degradado => "degradado",
            Estado::HuecoPuro => "hueco_puro",
            Estado::SinFix => "sin_fix",
            Estado::Congelado => "congelado",
        }
    }

    /// Nombre para el humano, en el panel y en el informe del humo.
    pub fn texto(self) -> &'static str {
        match self {
            Estado::Valido => "válido con precisión",
            Estado::Degradado => "degradado (precisión mala)",
            Estado::HuecoPuro => "ausente: hueco puro",
            Estado::SinFix => "ausente: ticks sin fix",
            Estado::Congelado => "congelado (G26)",
        }
    }
}

/// Qué se espera ver en el teléfono durante el tramo. Es una **expectativa**, no
/// un estado que el feed publique: el teléfono no tiene ninguna propiedad que
/// diga «estoy degradado» (D1); lo que hay es lo que sale por el puerto.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Espera {
    /// Valor de `pos_has_fix` que debe verse en todo el tramo.
    pub has_fix: bool,
    /// Precisión declarada que debe llegar al resto de la aplicación.
    pub acc_m: f64,
    /// La posición no se mueve (en el congelado es la esencia del estado; en los
    /// demás el coche avanza y una posición quieta sería un fallo).
    pub posicion_quieta: bool,
    /// Qué hace la cuenta muerta en el tramo.
    pub cuenta_muerta: CuentaMuerta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuentaMuerta {
    /// No se espera nada concreto: el estado no la provoca ni la corta.
    DaIgual,
    /// Tiene que verse entrar dentro del tramo.
    Entra,
    /// El tramo es la recuperación: tiene que verse salir.
    Sale,
}

/// Una tanda con su tramo marcado. `desde_ms`/`hasta_ms` son de traza y caen
/// dentro de `0..=duracion_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tanda {
    pub estado: Estado,
    pub ticks: Vec<Tick>,
    pub desde_ms: i64,
    pub hasta_ms: i64,
    pub espera: Espera,
}

impl Tanda {
    pub fn nombre(&self) -> &'static str {
        self.estado.nombre()
    }
    /// Cuánto tarda en salir la tanda entera por el cable: del primer tick de la
    /// traza (borde inicial incluido) al último, más un paso.
    ///
    /// Se mide sobre los ticks, no sobre `desde`/`hasta`: ésos acotan el tramo de
    /// estado, y el borde final también viaja. Contar sólo hasta `hasta` cortaba ese
    /// borde — y con él los segundos de fix bueno con los que la cuenta muerta tiene
    /// que salir y el congelado tiene que sostenerse: el último banco se quedó en
    /// 3,7 s de posición quieta porque el emisor cerró antes (22/11).
    pub fn duracion_ms(&self) -> i64 {
        self.ticks
            .last()
            .map(|k| k.t_modelo_ms + PASO_MS)
            .unwrap_or(0)
    }
    /// Los ticks del tramo de estado (vacío en el hueco puro, y así debe ser).
    pub fn ticks_del_tramo(&self) -> Vec<&Tick> {
        self.ticks
            .iter()
            .filter(|t| t.t_modelo_ms >= self.desde_ms && t.t_modelo_ms < self.hasta_ms)
            .collect()
    }
    /// Los ticks del borde final: son los que sacan del estado.
    pub fn ticks_de_recuperacion(&self) -> Vec<&Tick> {
        self.ticks
            .iter()
            .filter(|t| t.t_modelo_ms >= self.hasta_ms)
            .collect()
    }
}

/// El banco completo, en el orden en que tiene sentido emitirlo: primero el caso
/// de control, luego los que se miden contra él.
pub fn banco_fijo() -> Vec<Tanda> {
    vec![
        tanda_valida(),
        tanda_degradada(),
        tanda_rearme(),
        tanda_hueco_puro(),
        tanda_sin_fix(),
        tanda_congelada(),
    ]
}

// ---------------------------------------------------------------------------
// Las tandas
// ---------------------------------------------------------------------------

/// Punto de partida de las tandas: el centro del banco de pruebas de siempre
/// (Casa de Campo, Madrid), en el mismo barrio que las rutas del diseñador.
const LAT0: f64 = 40.4165;
const LON0: f64 = -3.7480;

/// Cuánto avanza un tick en grados. A esta latitud un grado de longitud son
/// ~85,1 km, así que 1,4 m (14 m/s cada 100 ms) son ~1,645e-5°. Se calcula una
/// vez con esta aproximación plana: para un banco de unos 400 m de recorrido el
/// error es de centímetros, y aquí lo que importa es el ritmo, no la geodesia.
fn paso_grados() -> (f64, f64) {
    let metros = VELOCIDAD_KMH / 3.6 * (PASO_MS as f64 / 1000.0);
    let por_grado_lat = 111_320.0;
    let por_grado_lon = 111_320.0 * LAT0.to_radians().cos();
    (metros / por_grado_lat, metros / por_grado_lon)
}

/// El tick de la tanda que avanza hacia el este. `i` es el índice de traza.
fn tick_avanzando(i: i64, acc_m: f64, ok: bool) -> Tick {
    let (dlon, dlat) = (paso_grados().1 * i as f64, paso_grados().0 * i as f64);
    Tick::nuevo(
        0,
        i * PASO_MS,
        LAT0 + dlat,
        LON0 + dlon,
        VELOCIDAD_KMH,
        acc_m,
        ok,
    )
}

/// Rellena una tanda: `[0, desde)` válido, `[desde, hasta)` con el estado, y
/// `[hasta, hasta + borde)` otra vez válido. `n` se numera aquí, sobre la tanda
/// completa: el emisor lo reemplaza, pero que venga correcto sirve para leer el
/// registro del teléfono a ojo.
fn armar(estado: Estado, desde_ms: i64, hasta_ms: i64, espera: Espera) -> Tanda {
    let fin = hasta_ms + BORDE_MS;
    let mut ticks = Vec::new();
    let mut n = 0u64;
    let mut i = 0i64;
    while i * PASO_MS < fin {
        let t = i * PASO_MS;
        let en_estado = t >= desde_ms && t < hasta_ms;
        let mut tick = match (estado, en_estado) {
            (_, false) => tick_avanzando(i, ACC_BUENA_M, true),
            // En el hueco puro no se emite: la traza se queda sin casilla y el
            // móvil no recibe nada. Es lo que hace un receptor en un túnel largo
            // (D3), no una orden nuestra de callar.
            (Estado::HuecoPuro, true) => {
                i += 1;
                continue;
            }
            (Estado::Valido, true) => tick_avanzando(i, ACC_BUENA_M, true),
            // Degradado: la posición es la misma que tendría; sólo cambia la
            // precisión declarada. Si además moviéramos la posición no se sabría
            // qué de lo que se ve lo causó el `acc`.
            (Estado::Degradado, true) => tick_avanzando(i, ACC_MALA_M, true),
            // `ok=0` con la posición avanzada: es el tick que un receptor manda
            // cuando dice «no tengo fix» y sigue enseñando su última solución, o
            // la solución que no acaba de fijar. Lo que mira el port es la
            // bandera, no el salto.
            (Estado::SinFix, true) => tick_avanzando(i, ACC_MALA_M, false),
            // G26 como lo implementa el generador: posición, precisión y rumbo
            // del último tick emitido antes del tramo, `has_fix` verdadero, y
            // velocidad 0 con `congelar_velocidad` (el valor por defecto).
            (Estado::Congelado, true) => {
                let ancla = ticks.last().cloned().unwrap_or_else(|| tick_avanzando(i, ACC_BUENA_M, true));
                Tick::nuevo(0, t, ancla.lat, ancla.lon, 0.0, ancla.acc_m, true)
            }
        };
        // `n` cuenta los ticks que sí se emiten. El emisor lo reasigna al encolarla,
        // así que no es contrato: sólo sirve para leer el registro del teléfono.
        tick.n = n;
        n += 1;
        ticks.push(tick);
        i += 1;
    }
    Tanda {
        estado,
        ticks,
        desde_ms,
        hasta_ms,
        espera,
    }
}

/// Caso de control: si éste no se ve, lo demás no vale.
pub fn tanda_valida() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_VALIDO_MS;
    armar(
        Estado::Valido,
        desde,
        hasta,
        Espera { has_fix: true, acc_m: ACC_BUENA_M, posicion_quieta: false, cuenta_muerta: CuentaMuerta::DaIgual },
    )
}

/// La precisión declarada tiene que propagarse al resto de la aplicación; el
/// tick sigue siendo un fix válido.
pub fn tanda_degradada() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_DEGRADADO_MS;
    armar(
        Estado::Degradado,
        desde,
        hasta,
        Espera { has_fix: true, acc_m: ACC_MALA_M, posicion_quieta: false, cuenta_muerta: CuentaMuerta::DaIgual },
    )
}

/// Rearme: fix bueno otra vez, y nada más. Va entre el degradado y el hueco para
/// que la cuenta muerta llegue apagada al hueco y se pueda medir cuánto tarda en
/// entrar; sin esto el hueco empieza con la cuenta ya encendida y esa medida no
/// existe (22/11, en el primer banco contra el teléfono).
pub fn tanda_rearme() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_REARME_MS;
    armar(
        Estado::Valido,
        desde,
        hasta,
        Espera { has_fix: true, acc_m: ACC_BUENA_M, posicion_quieta: false, cuenta_muerta: CuentaMuerta::Sale },
    )
}

/// Ocho segundos sin emitir nada. Entra la cuenta muerta por silencio, y sale
/// con los tres fixes buenos del borde final.
pub fn tanda_hueco_puro() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_HUECO_MS;
    armar(
        Estado::HuecoPuro,
        desde,
        hasta,
        Espera { has_fix: true, acc_m: ACC_BUENA_M, posicion_quieta: false, cuenta_muerta: CuentaMuerta::Entra },
    )
}

/// Ticks que llegan y dicen `ok=0`. Otro camino del port: el fix inválido se
/// detecta al recibir, no por silencio.
pub fn tanda_sin_fix() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_SIN_FIX_MS;
    armar(
        Estado::SinFix,
        desde,
        hasta,
        Espera { has_fix: false, acc_m: ACC_MALA_M, posicion_quieta: false, cuenta_muerta: CuentaMuerta::Entra },
    )
}

/// El receptor clavado: misma posición durante doce segundos, `has_fix`
/// verdadero, velocidad declarada 0. No es una pérdida y no debe tratarse como
/// tal: la cuenta muerta no tiene nada que hacer aquí.
pub fn tanda_congelada() -> Tanda {
    let desde = BORDE_MS;
    let hasta = desde + TRAMO_CONGELADO_MS;
    armar(
        Estado::Congelado,
        desde,
        hasta,
        Espera { has_fix: true, acc_m: ACC_BUENA_M, posicion_quieta: true, cuenta_muerta: CuentaMuerta::DaIgual },
    )
}

// ---------------------------------------------------------------------------
// Pruebas
// ---------------------------------------------------------------------------

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Los cinco estados del AC, en orden — y con el rearme del hueco en su sitio.
    /// Que «valido» aparezca dos veces no es un descuido: el segundo no es un
    /// estado por medir, es lo que apaga la cuenta muerta que encendió el
    /// degradado para que la entrada del hueco sea medible.
    #[test]
    fn el_banco_trae_los_cinco_estados_en_orden() {
        let nombres: Vec<&str> = banco_fijo().iter().map(|t| t.nombre()).collect();
        assert_eq!(
            nombres,
            vec!["valido", "degradado", "valido", "hueco_puro", "sin_fix", "congelado"]
        );
        let b = banco_fijo();
        assert_eq!(b[2].espera.acc_m, ACC_BUENA_M, "el rearme tiene que ser fix bueno de verdad");
        assert!(
            b[2].hasta_ms - b[2].desde_ms >= TRAMO_REARME_MS,
            "y lo bastante largo para que la cuenta muerta se suelte (~1,6 s)"
        );
    }

    /// La prueba que sostiene el AC del hueco: si la tanda tuviera un tick dentro
    /// no habría hueco que medir, y el móvil no se callaría nunca.
    #[test]
    fn en_el_hueco_puro_no_hay_ni_un_tick() {
        let t = tanda_hueco_puro();
        assert_eq!(t.ticks_del_tramo().len(), 0, "un hueco con ticks dentro no es un hueco");
        assert!(
            !t.ticks.is_empty(),
            "y sí hay bordes: sin principio no hay fix que perder, sin final no hay recuperación"
        );
        let antes = t.ticks.iter().filter(|k| k.t_modelo_ms < t.desde_ms).count();
        let despues = t.ticks.iter().filter(|k| k.t_modelo_ms >= t.hasta_ms).count();
        assert!(antes > 0 && despues >= 3, "hay que ver DR entrar ({antes}) y salir ({despues})");
        // El salto se nota en el reloj de la traza: los ticks del hueco no existen,
        // y lo que falta son milisegundos, no números de serie.
        let ultimo = t.ticks.iter().find(|k| k.t_modelo_ms >= t.hasta_ms).unwrap();
        let primero = t.ticks.iter().rev().find(|k| k.t_modelo_ms < t.desde_ms).unwrap();
        assert!(
            ultimo.t_modelo_ms - primero.t_modelo_ms >= TRAMO_HUECO_MS,
            "el hueco dura lo que dice: {} ms",
            ultimo.t_modelo_ms - primero.t_modelo_ms
        );
    }

    #[test]
    fn el_congelado_repite_posicion_con_fix_y_sin_velocidad() {
        let t = tanda_congelada();
        let tramo = t.ticks_del_tramo();
        assert!(tramo.len() > 50, "doce segundos a 100 ms son doce docenas de ticks: {}", tramo.len());
        let primera = (tramo[0].lat, tramo[0].lon);
        for k in &tramo {
            assert_eq!((k.lat, k.lon), primera, "un receptor clavado no se pasea");
            assert!(k.ok, "G26 no es una pérdida: `has_fix` sigue siendo verdadero");
            assert_eq!(k.spd_ms, 0.0, "con `congelar_velocidad`, la velocidad declarada es 0");
        }
        // Y el borde final vuelve a moverse; si no, no se podría distinguir de
        // una emisión parada.
        let despues = t.ticks_de_recuperacion();
        assert!(despues.last().unwrap().lat > primera.0, "después del congelado la traza anda");
    }

    #[test]
    fn degradado_y_valido_solo_difieren_en_lo_que_declaran() {
        let v = tanda_valida();
        let d = tanda_degradada();
        assert_eq!(v.ticks.len(), d.ticks.len());
        for (a, b) in v.ticks.iter().zip(d.ticks.iter()) {
            if a.t_modelo_ms >= v.desde_ms && a.t_modelo_ms < v.hasta_ms {
                assert_eq!(a.acc_m, ACC_BUENA_M);
                assert_eq!(b.acc_m, ACC_MALA_M, "aquí es donde se ve el degradado");
                assert_eq!((a.lat, a.lon), (b.lat, b.lon), "la posición no se toca: si no, no se sabría qué causó qué");
                assert!(a.ok && b.ok, "ninguno de los dos es un fix perdido");
            }
        }
    }

    /// `ok=0` es una bandera, no una posición rara: el port lo detecta al
    /// recibir, y por eso es otra variante que el hueco puro.
    #[test]
    fn los_ticks_sin_fix_llegan_y_dicen_que_no() {
        let t = tanda_sin_fix();
        let tramo = t.ticks_del_tramo();
        assert!(tramo.len() > 30, "seis segundos de ticks: {}", tramo.len());
        assert!(tramo.iter().all(|k| !k.ok), "todo el tramo declara no-tengo-fix");
        assert!(t.ticks_de_recuperacion().iter().all(|k| k.ok), "y el borde final vuelve a tenerlo");
        // La posición del tramo avanza: un receptor sin fix sigue mandando
        // soluciones malas, no se queda quieto (eso es el congelado).
        let a = tramo.first().unwrap();
        let b = tramo.last().unwrap();
        assert_ne!((a.lat, a.lon), (b.lat, b.lon));
    }

    /// Que el banco sea determinista es lo que permite comparar dos builds y dos
    /// tardes distintas: mismas entradas, mismas tandas, mismas ventanas.
    #[test]
    fn el_banco_es_el_mismo_cada_vez() {
        let una = banco_fijo();
        let otra = banco_fijo();
        assert_eq!(una, otra);
        // La duración va con la tanda, no con el estado: el rearme es `Valido` y
        // dura cuatro segundos, no doce. Por eso la lista se escribe a mano — si
        // alguien cambia una constante, aquí se nota.
        let esperado = [
            ("valido", TRAMO_VALIDO_MS),
            ("degradado", TRAMO_DEGRADADO_MS),
            ("valido", TRAMO_REARME_MS),
            ("hueco_puro", TRAMO_HUECO_MS),
            ("sin_fix", TRAMO_SIN_FIX_MS),
            ("congelado", TRAMO_CONGELADO_MS),
        ];
        assert_eq!(una.len(), esperado.len());
        for (t, (nombre, ms)) in una.iter().zip(esperado) {
            assert_eq!(t.ticks.first().unwrap().t_modelo_ms, 0, "la traza empieza en cero");
            assert!(t.hasta_ms > t.desde_ms);
            assert_eq!(t.nombre(), nombre, "el banco se te ha descosido");
            assert_eq!(t.hasta_ms, t.desde_ms + ms, "{} dura otra cosa", nombre);
        }
    }

    /// Las duraciones del AC no son un capricho: el hueco tiene que durar más de
    /// lo que tarda el vigilante de silencio en dar el fix por perdido (3 s), y
    /// los tramos de estado lo bastante para que el teléfono los muestree.
    /// Se mide sobre las tandas armadas, no sobre las constantes: lo que importa
    /// es que el tramo que sale por el cable dure lo que hace falta, y así se
    /// cuela menos si un día el banco se compone de otra manera.
    #[test]
    fn los_tramos_duran_lo_que_hace_falta() {
        let dur = |t: &Tanda| t.hasta_ms - t.desde_ms;
        let borde = |t: &Tanda| {
            t.ticks_de_recuperacion()
                .last()
                .map(|k| k.t_modelo_ms - t.hasta_ms)
                .unwrap_or(0)
        };
        let h = tanda_hueco_puro();
        // El vigilante de silencio del port tarda tres segundos: un hueco más
        // corto no le da tiempo a entrar y no se mediría nada.
        assert!(dur(&h) > 3_000, "el hueco dura {} ms", dur(&h));
        // Del fix inválido hay que poder ver más de un sondeo.
        assert!(dur(&tanda_sin_fix()) >= 3_000);
        // Y en el congelado caben doce docenas de ticks clavados.
        assert!(tanda_congelada().ticks_del_tramo().len() >= 60);
        for t in banco_fijo() {
            assert!(borde(&t) >= 3_000, "el borde de {} mide {} ms", t.nombre(), borde(&t));
        }
    }

    /// La duración que ve el emisor es la de la traza **entera**, borde final
    /// incluido. Es un número distinto del tramo de estado, y la diferencia es justo
    /// lo que el humo necesita para ver salir la cuenta muerta y sostener el
    /// congelado: si alguna vez vuelve a coincidir con `hasta - desde`, el emisor
    /// está cerrando antes de tiempo (22/11).
    #[test]
    fn la_duracion_de_la_tanda_incluye_los_bordes() {
        for t in banco_fijo() {
            let tramo = t.hasta_ms - t.desde_ms;
            assert!(
                t.duracion_ms() >= tramo + 2 * BORDE_MS,
                "{}: la tanda mide {} ms y su tramo {}; falta un borde",
                t.nombre(),
                t.duracion_ms(),
                tramo
            );
        }
        // Y el banco tiene que dar tiempo de sobra para los cinco estados: si un día
        // baja de dos minutos, el muestreo del humo (que va por su cuenta) se queda
        // corto y el evaluador sentencia sin datos.
        let total: i64 = banco_fijo().iter().map(|t| t.duracion_ms()).sum();
        assert!(total > 120_000, "el banco entero dura {} s", total / 1000);
    }

}
