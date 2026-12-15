# Produce one compact JSON record per player only after validating the whole list.
def require($condition; $message):
  if $condition then . else error($message) end;
def printable:
  type == "string" and test("\\S") and (test("[[:cntrl:]]") | not);
def output:
  printable and length <= 255 and test("^[A-Za-z0-9_][A-Za-z0-9_.-]*$");
def endpoint:
  printable and length <= 255 and
  test("^([a-zA-Z0-9_][a-zA-Z0-9_.-]*(:[0-9]{1,5})?|\\[[0-9A-Fa-f:]+\\]:[0-9]{1,5})$") and
  ((test(":[0-9]+$") | not) or (split(":")[-1] | tonumber | . >= 1 and . <= 65535));
def entity:
  type == "string" and test("^(switch|input_boolean|light|fan|media_player)\\.[a-z0-9_]{1,200}$");
(if .server == null then "" else .server end) as $server |
if .extra_players == null then .extra_players = [] else . end |
require($server == "" or ($server | endpoint); "Use a server hostname or IP and optional port 1-65535") |
require((.extra_players | type == "array" and length < 8); "At most seven additional players") |
[{id:"main", name, sink:(.sink // ""), power_entity}] + .extra_players |
map(.power_entity = (.power_entity // "")) |
require(all(.[]; .power_entity == "" or (.power_entity | entity)); "Use an entity ID such as switch.amplifier for the power switch") |
require(all(.[]; .id | printable and test("^[a-z0-9_-]{1,32}$")); "Use a short lowercase permanent ID") |
require((map(.id) | unique | length) == length; "Duplicate player ID (main is reserved)") |
require(all(.[]; .name | printable and utf8bytelength <= 63 and (startswith("-") | not)); "Names must be 1-63 UTF-8 bytes without controls or a leading hyphen") |
require(all(.[]; (.id == "main" and .sink == "") or (.sink | output)); "Use the exact PulseAudio sink name") |
require((map(.sink) | unique | length) == length; "Choose a different sink for each output") |
.[] + {server:$server}
