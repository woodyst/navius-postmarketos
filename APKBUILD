# Maintainer: Eduardo García-Mádico Portabella <woodyst@gmail.com>
pkgname=navius
pkgver=1.0.19
pkgrel=0
pkgdesc="GPS navigator (offline, OSM-based)"
url="https://github.com/woodyst/navius-postmarketos"
arch="aarch64"
license="GPL-3.0-or-later"
depends="
	qt5-qtbase
	qt5-qtdeclarative
	qt5-qtquickcontrols2
	qt5-qtlocation
	qt5-qtsvg
	qt5-qtmultimedia
	qt5-qtsensors
	qt5-qtwayland
	qt5-qtbase-sqlite
	pulseaudio-utils
	mapbox-gl-qml
	espeak-ng
	piper-tts
	sqlite-libs
	gettext
	geoclue
	qt6-qtdeclarative
	qt6-qtwebengine
	qt6-qtbase-wayland
	"
# qt6-*: SOLO para el visor de Google Maps (extras/gmaps/navius-gmaps.qml),
# que corre como proceso aparte con el qmlscene de Qt6 porque en Alpine no hay
# QtWebEngine para Qt5 (ver src/nav_proc.rs). Sin ellos la app funciona igual,
# solo que no aparece el botón "Buscar en Google Maps".
# piper-tts es rhasspy/piper (motor TTS neural) compilado nativo para musl
# contra onnxruntime/espeak-ng/fmt/spdlog del sistema — ya no gcompat ni
# binario glibc vendorizado. Se llama así y no "piper" porque en Alpine ese
# nombre ya lo ocupa libratbag/Piper, una GUI para ratones sin relación.
makedepends="
	cargo
	rust
	qt5-qtbase-dev
	qt5-qtdeclarative-dev
	qt5-qtlocation-dev
	qt5-qtquickcontrols2-dev
	gettext
	autoconf
	automake
	libtool
	pcre2-dev
	popt-dev
	"
# gettext (no gettext-tiny) para xgettext/msgmerge/msgfmt en build.rs — ambos
# paquetes proveen los mismos comandos y se pisan entre sí, apk no deja tener
# los dos a la vez.
# !tracedeps ya NO hace falta (Fase 8): piper es ahora un binario musl nativo
# normal, sin entradas NEEDED glibc que el rastreador de abuild no entienda.
options="!check net"  # net: cargo descarga los crates en build()

source="$pkgname-$pkgver.tar.gz::https://github.com/woodyst/navius-postmarketos/archive/refs/tags/$pkgver.tar.gz"
builddir="$srcdir/navius-postmarketos-$pkgver"

# Para iterar sin publicar una release:
#   pmbootstrap build --src <ruta-al-checkout> navius
# (--src ignora source= y usa el árbol local)

# El tarball incluye extras/mimic (fuente de Mimic1 recortada: solo las libs y
# la voz HTS que se usan, sin las voces en inglés que el build desactiva).

prepare() {
	# Workaround del chroot de pmbootstrap en ia (16/12/2026): crossdirect
	# lanza el gcc del native chroot, que busca cc1/cc1plus y
	# liblto_plugin.so en usr/lib/gcc/<triple>/<ver>/ (y plugin/) pero Alpine
	# los instala en usr/libexec/... — faltan los enlaces y toda compilación
	# falla con «cannot execute 'cc1'» / «liblto_plugin.so not found».
	# Se enlazan donde crossdirect los busca. Se hace en prepare() porque el
	# fallo ocurre ANTES de build() (lo verifica abuild/crossdirect al validar).
	if [ -d /native/usr/lib/crossdirect ]; then
		local _td _tv _root
		for _root in /native/usr /usr; do
			[ -d "$_root/lib/gcc" ] || continue
			for _td in "$_root"/lib/gcc/*/; do
				for _tv in "$_td"*/; do
					local _rel="${_td#"$_root"/lib/gcc/}"
					local _src="$_root/libexec/${_rel}${_tv#"$_td"}"
					mkdir -p "${_tv}plugin" 2>/dev/null || true
					for _f in cc1 cc1plus lto1 liblto_plugin.so; do
						if [ -f "${_src}$_f" ] && [ ! -e "${_tv}$_f" ]; then
							ln -sf "${_src}$_f" "${_tv}$_f" 2>/dev/null || true
							[ "$_f" = liblto_plugin.so ] && \
								ln -sf "${_src}$_f" "${_tv}plugin/$_f" 2>/dev/null || true
						fi
					done
				done
			done
		done
	fi
}

build() {
	# Workaround del chroot de pmbootstrap en ia (16/12/2026): el wrapper
	# crossdirect está roto (falta liblto_plugin.so / cc1plus) y el configure
	# de mimic falla con «C compiler cannot create executables». Se usa el
	# gcc nativo del buildroot aarch64, que sí funciona.
	# Se exporta CC/CXX y además un PATH con preferencia por los compiladores
	# nativos: los scripts de autoconf de mimic llaman a `cc` a secas y el
	# wrapper crossdirect del PATH de abuild está roto (falta cc1).
	export CC=/usr/bin/gcc CXX=/usr/bin/g++
	mkdir -p "$srcdir/native-cc"
	ln -sf /usr/bin/gcc  "$srcdir/native-cc/cc"
	ln -sf /usr/bin/g++  "$srcdir/native-cc/c++"
	export PATH="$srcdir/native-cc:$PATH"

	# ── Mimic HTS (motor TTS en español) ────────────────────────────────
	# Recompila mimic1 (MycroftAI/mimic1) nativamente para musl/aarch64.
	# El configure.ac agrupa cmu_grapheme_lang/lex (que SÍ necesitamos) bajo
	# las flags de soporte "indic" — no deshabilitarlas pese al nombre.
	# vid_gb_ap/kal/kal16/awb/rms/slt(no-hts) son voces en inglés que no
	# usamos; una de ellas (vid_gb_ap) directamente no compila tal cual
	# viene el árbol fuente (falta un fichero), de ahí quedar fuera.
	cd "$builddir"/extras/mimic
	# Mimic NO se recompila si no ha cambiado (solución bpi): el caché vive
	# en /var/cache/distfiles (montado persistente en el chroot de abuild,
	# sobrevive a los builddir desechados). Si no existe, se compila una vez
	# y se guarda ahí para las siguientes.
	_cache_dir=/var/cache/distfiles
	if [ ! -f _build/.libs/libttsmimic_lang_cmu_us_slt_hts.a ]; then
		if [ -f "$_cache_dir/navius-mimic-build.tar.gz" ]; then
			tar xzf "$_cache_dir/navius-mimic-build.tar.gz"
		else
	./autogen.sh
	rm -rf _build && mkdir _build
	cd _build
	../configure --prefix=/usr/local \
		--disable-vid_gb_ap --disable-cmu_us_kal --disable-cmu_us_kal16 \
		--disable-cmu_us_awb --disable-cmu_us_rms --disable-cmu_us_slt

	# Placeholder: el Makefile generado exige este fichero como prerequisito
	# de "all-am" (voicesinstall_DATA) aunque no existe en el árbol fuente
	# upstream — no usamos la voz de demo de mimic1, solo sus libs. mkdir -p
	# porque el árbol recortado de mimic no trae el directorio voices/.
	mkdir -p ../voices
	touch ../voices/cmu_us_slt_hts.htsvoice

	# GCC 15 trata -Wstringop-overflow como error por defecto sobre un
	# vsprintf fortificado en cst_file_stdio.c; falsa alarma de análisis
	# estático más estricto, no un bug real — se downgradea sin tocar el
	# código vendorizado.
		make -j"$(nproc)" \
			CFLAGS="-Wno-error=stringop-overflow" \
			CPPFLAGS="-Wno-error=stringop-overflow"
		# Genera el caché para los siguientes builds (desde extras/mimic/)
		cd ..
		tar czf "$_cache_dir/navius-mimic-build.tar.gz" _build
	fi
	fi

	MIMIC_SRC="$builddir"/extras/mimic
	MIMIC_LIBS="$MIMIC_SRC"/_build/.libs
	cd "$builddir"
	gcc -O2 \
		-I"$MIMIC_SRC"/include -I"$MIMIC_SRC"/_build/include \
		-I"$MIMIC_SRC"/lang -I"$MIMIC_SRC"/lang/cmu_grapheme_lang \
		-I"$MIMIC_SRC"/src/hts/hts_engine_API/include \
		-o mimic_hts_es \
		vendor/mimic_hts/mimic_hts_es.c vendor/mimic_hts/es_hts_g2p.c \
		-Wl,--start-group \
		"$MIMIC_LIBS"/libttsmimic_lang_cmu_grapheme_lang.a \
		"$MIMIC_LIBS"/libttsmimic_lang_cmu_grapheme_lex.a \
		"$MIMIC_LIBS"/libttsmimic_lang_cmu_us_slt_hts.a \
		"$MIMIC_LIBS"/libttsmimic_lang_cmulex.a \
		"$MIMIC_LIBS"/libttsmimic.a \
		-Wl,--end-group -lm -lpthread

	# ── PicoTTS (motor TTS de respaldo, varios idiomas) ─────────────────
	# Nota: los dos fixes de código en vendor/picotts (picoapi.c,
	# pico2wave.c) ya están aplicados en el repo — no son parte de este
	# build() sino correcciones permanentes de portabilidad musl.
	cd "$builddir"/vendor/picotts/svoxpico
	# Igual que mimic: caché persistente en /var/cache/distfiles para no
	# recompilar svoxpico (autotools completo) en cada build.
	if [ ! -f .libs/libttspico.a ]; then
		rm -rf autom4te.cache .libs Makefile configure aclocal.m4 config.log \
			config.status libtool ltmain.sh compile depcomp install-sh \
			missing config.guess config.sub *.lo *.o Makefile.in libttspico.la \
			2>/dev/null || true
		if [ -f /var/cache/distfiles/navius-picotts-build.tar.gz ]; then
			tar xzf /var/cache/distfiles/navius-picotts-build.tar.gz
		else
			./autogen.sh
			./configure
			make -j"$(nproc)"
			tar czf /var/cache/distfiles/navius-picotts-build.tar.gz .libs
		fi
	fi

	# picolangdir es solo el default compilado — en runtime nav_tts.rs
	# siempre pasa NAVIUS_PICO_LANG (ver pico2wave.c:72), pero deben
	# coincidir para que funcione también si se invoca pico2wave a mano.
	cd "$builddir"/vendor/picotts
	gcc -I. -I./svoxpico -Wall -O2 \
		-Dpicolangdir=\"/usr/lib/navius/lib/picotts-lang\" \
		-c -o pico2wave.o src/pico2wave.c
	gcc -I./svoxpico -Wall -O2 pico2wave.o svoxpico/.libs/libttspico.a \
		-o pico2wave -lm -lpopt

	# ── Shims propios (no paquetes del sistema) ─────────────────────────
	cd "$builddir"
	gcc -shared -fPIC -o libpcaudio.so.0 src/libpcaudio_stub.c
	# Sin -ldl: en musl dlopen/dlsym viven en libc, -ldl genera una entrada
	# NEEDED "libdl.so.2" sin paquete real que la satisfaga (rompe abuild).
	gcc -shared -fPIC -o libpiper_limit.so src/libpiper_limit.c

	# ── navius (Rust + Qt5 vía qmetaobject) ─────────────────────────────
	# INSTALL_DIR: build.rs escribe ahí los .mo compilados (xgettext/
	# msgmerge/msgfmt corren como parte del build). Se usa un directorio
	# de staging propio (no $pkgdir directamente) para no romper la
	# convención de abuild de que solo package() escribe en $pkgdir.
	export INSTALL_DIR="$builddir"/_locale_stage
	mkdir -p "$INSTALL_DIR"
	# GETTEXT_SYSTEM=1: el crate gettext-sys (dependencia de gettext-rs) por
	# defecto compila su PROPIA copia vendorizada de GNU gettext completo
	# desde fuente (con -fanalyzer, muy lento, ~15-20 min) en vez de usar el
	# gettext del sistema ya instalado (makedepends ya lo declara). El
	# clickable.yaml original de Ubuntu Touch ya usaba esta misma variable.
	export GETTEXT_SYSTEM=1
	# El chroot de pmbootstrap fija RUSTC_WRAPPER=sccache por defecto (para los
	# builds del ecosistema pmOS en CI) pero sccache no está instalado ahí —
	# quitarlo evita que cargo falle nada más arrancar. Fuera de pmbootstrap
	# la variable no existe y esto no hace nada.
	unset RUSTC_WRAPPER
	# La versión que muestra la app sale de aquí (pkgver), no de Cargo.toml:
	# main.rs la lee con option_env!("NAVIUS_VERSION"). Así el número solo se
	# mantiene en un sitio, el del paquete.
	export NAVIUS_VERSION="$pkgver"
	# Las dependencias de Rust NO se descargan ni compilan de cero en cada
	# build (mismo patrón que el caché de mimic): el registry cacheado vive
	# en extras/cargo-cache.tar.gz DENTRO del árbol fuente (fuera de git, lo
	# sincroniza rsync a la máquina de build). Si existe se extrae y se
	# compila offline; si no, la primera vez se descarga todo (y el tarball
	# se genera a mano en el árbol una vez, con el script de más abajo).
	export CARGO_HOME="$builddir/.cargo-cache"
	if [ -f /var/cache/distfiles/navius-cargo-cache.tar.gz ]; then
		mkdir -p "$CARGO_HOME"
		tar xzf /var/cache/distfiles/navius-cargo-cache.tar.gz -C "$CARGO_HOME"
		cargo build --release --locked --offline || cargo build --release --locked
	else
		cargo build --release --locked
		# Guarda el registry cacheado para los siguientes builds (los
		# builddir se desechan; /var/cache/distfiles persiste)
		tar czf /var/cache/distfiles/navius-cargo-cache.tar.gz -C "$CARGO_HOME" .
	fi
}

package() {
	install -Dm755 "$builddir"/target/release/navius \
		"$pkgdir"/usr/bin/navius
	# .desktop, icono y metainfo con el ID inverso com.egpsistemas.Navius:
	# GNOME Software (la "tienda" de Phosh) empareja los tres por ese nombre,
	# y sin el metainfo la app no aparece en el catálogo con descripción.
	install -Dm644 "$builddir"/com.egpsistemas.Navius.desktop \
		"$pkgdir"/usr/share/applications/com.egpsistemas.Navius.desktop
	install -Dm644 "$builddir"/assets/logo.svg \
		"$pkgdir"/usr/share/icons/hicolor/scalable/apps/com.egpsistemas.Navius.svg
	install -Dm644 "$builddir"/com.egpsistemas.Navius.metainfo.xml \
		"$pkgdir"/usr/share/metainfo/com.egpsistemas.Navius.metainfo.xml

	install -d "$pkgdir"/usr/share/locale
	cp -a "$builddir"/_locale_stage/share/locale/. "$pkgdir"/usr/share/locale/

	# Todos los binarios/datos propios (no cubiertos por paquetes del
	# sistema) viven bajo APP_ROOT/lib = /usr/lib/navius/lib (ver
	# APP_ROOT en nav_tts.rs) — nav_tts.rs construye estas rutas en runtime,
	# no cambiar la estructura sin actualizar ese fichero también.
	local navlib="$pkgdir"/usr/lib/navius/lib
	install -d "$navlib"

	install -Dm755 "$builddir"/mimic_hts_es "$navlib"/mimic_hts_es
	install -Dm644 "$builddir"/vendor/mimic_hts_voice/cstr_upc_upm_spanish_hts.htsvoice \
		"$navlib"/mimic-data/cstr_upc_upm_spanish_hts.htsvoice

	install -Dm755 "$builddir"/vendor/picotts/pico2wave "$navlib"/pico2wave
	install -d "$navlib"/picotts-lang
	cp -a "$builddir"/vendor/picotts/lang/. "$navlib"/picotts-lang/

	install -Dm755 "$builddir"/libpcaudio.so.0    "$navlib"/libpcaudio.so.0
	install -Dm755 "$builddir"/libpiper_limit.so  "$navlib"/libpiper_limit.so

	# Visor de Google Maps (QML de Qt6, lo ejecuta nav_proc.rs con qmlscene)
	install -Dm644 "$builddir"/extras/gmaps/navius-gmaps.qml \
		"$pkgdir"/usr/share/navius/navius-gmaps.qml

	# piper ya no se instala aquí (Fase 8): viene del paquete "piper" propio
	# (depends=, /usr/bin/piper + /usr/lib/libpiper_phonemize.so*).
}

sha512sums="
ee068885eb644858b68760a6e4876855ba622a31b6e1aed3fe5ef35cbf053f23b7a8ee8fe89bd2d1d9c42072b6cace0969106010458a1abd66fed323b0c1bfea  navius-1.0.13.tar.gz
"
