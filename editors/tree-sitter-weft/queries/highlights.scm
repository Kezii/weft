; Capture names common to Zed, Neovim and Helix (dotted names fall back to
; their prefix when a theme lacks them). Patterns do not overlap, so the
; result does not depend on the editor's precedence rules.

["use" "as" "part" "kicad" "pin" "pins" "alias" "dir" "domain" "swappable" "iface" "interface" "netclass" "module" "const" "ends" "net" "nc" "bom"] @keyword

["--" "~" "@" ".." "..=" "+" "-" "*" "/" "%"] @operator
(glob) @operator
["=" ":" "::" "."] @punctuation.delimiter
["," ";"] @punctuation.delimiter
["(" ")" "[" "]" "{" "}"] @punctuation.bracket

(line_comment) @comment
(block_comment) @comment
(string) @string
(escape_sequence) @string.escape
(number) @number

; namespaces and the item at the end of a path
(path (identifier) @module . "::")
(use_declaration (identifier) @module)
(use_item name: (identifier) @type)

; definitions
(part_definition name: (identifier) @type)
(part_definition base: (path (identifier) @type .))
(interface_definition name: (identifier) @type)
(netclass_definition name: (identifier) @type)
(net_spec class: (path (identifier) @type .))
(module_definition name: (identifier) @function)
(port name: (identifier) @variable.parameter)
(module_ends left: (identifier) @variable.parameter)
(module_ends right: (identifier) @variable.parameter)
(port type: (path (identifier) @type .))
(bom_entry part: (path (identifier) @type .))
(bom_selector name: (identifier) @property)

; part and interface bodies
(direction) @constant
(field_assignment name: (identifier) @property)
(iface_declaration name: (identifier) @property)
(iface_declaration type: (path (identifier) @type .))
(signal_target signal: (identifier) @property)
(signal_declaration name: (identifier) @property)
(signal_declaration type: (path (identifier) @type .))
(pin_name) @property

; statements
(net_item name: (identifier) @variable)
(net_declaration type: (path (identifier) @type .))
(repeat_element count: (identifier) @variable)
(binding name: (identifier) @variable)
(named_call name: (identifier) @variable)
(named_call_ends name: (identifier) @variable)
(call callee: (path (identifier) @constructor .))
(named_argument name: (identifier) @property)
(method_call method: (identifier) @function.method)
(node base: (identifier) @variable)
(node member: (identifier) @property)
