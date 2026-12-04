#!/bin/bash
# Снимок окна Полки на поддельном API без сети и без настоящего аккаунта.
#
#   tools/mock-api/shot.sh ИМЯ "ДЕЙСТВИЯ" [guest|auth] [ПЕРЕМЕННАЯ=ЗНАЧЕНИЕ...]
#
# Действия через пробел: click:X:Y, type:текст_с_подчёркиваниями_вместо_пробелов
# (только латиница), имя клавиши для xdotool (Escape, Return, Page_Down).
# Снимок кладётся в target/shots/ИМЯ.png. Нужны xvfb-run, xdotool, ImageMagick.
# Мок-сервер должен быть запущен: python3 tools/mock-api/mock_api.py 8765 crates/libsocial/tests/fixtures
set -e
root=$(cd "$(dirname "$0")/../.." && pwd)
name=$1; actions=$2; who=${3:-guest}; shift 3 || shift $#
home=${TMPDIR:-/tmp}/polka-mock/$who
mkdir -p "$home/config/polka" "$home/data" "$home/cache" "$root/target/shots"
echo 'api_mirrors = ["http://127.0.0.1:8765/api"]' > "$home/config/polka/config.toml"
if [ "$who" = auth ]; then
  # Поддельный токен: мок принимает любой, на настоящий сервер он не уйдёт.
  echo '{"access_token":"test","refresh_token":null,"token_type":"Bearer","expires_at":4102444800,"client_id":"1"}' > "$home/config/polka/token.json"
fi
env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" XDG_CACHE_HOME="$home/cache" \
  SLINT_BACKEND=winit-software NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 "$@" \
  timeout 90 xvfb-run -a -s "-screen 0 1280x840x24" bash -c "
    '$root/target/debug/polka' 2>>'$root/target/shots/app.log' &
    sleep ${WAIT:-8}
    xdotool search --name . | head -1 | xargs -I{} xdotool windowfocus {} 2>/dev/null
    sleep 0.5
    for a in $actions; do
      case \$a in
        click:*) IFS=: read _ x y <<< \"\$a\"; xdotool mousemove \$x \$y click 1 ;;
        type:*) t=\${a#type:}; xdotool type --delay 30 \"\${t//_/ }\" ;;
        *) xdotool key \$a ;;
      esac
      sleep 1
    done
    import -window root '$root/target/shots/$name.png'
    kill \$!"
echo "$root/target/shots/$name.png"
