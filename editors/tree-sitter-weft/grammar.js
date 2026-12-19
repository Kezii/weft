/**
 * Tree-sitter grammar for weft (.weft), the v0 language of weft/src/parse.rs.
 *
 * It is for editors (highlighting, brackets, indentation, outline): it is
 * deliberately lenient, and the compiler stays the reference for what is
 * valid. Keep it in step with the grammar comment at the top of parse.rs.
 */

const commaSep1 = (rule) => seq(rule, repeat(seq(',', rule)), optional(','));
const commaSep = (rule) => optional(commaSep1(rule));

const DIRECTIONS = [
  'In',
  'Out',
  'Io',
  'Od',
  'Oe',
  'Tri',
  'Passive',
  'PowerIn',
  'PowerOut',
  'Nc',
  'Free',
  'Unspecified',
];

module.exports = grammar({
  name: 'weft',

  extras: ($) => [/\s/, $.line_comment, $.block_comment],

  word: ($) => $.identifier,

  conflicts: ($) => [[$.array_size, $.slice_item]],

  rules: {
    source_file: ($) => repeat($._item),

    _item: ($) =>
      choice(
        $.use_declaration,
        $.part_definition,
        $.interface_definition,
        $.module_definition,
        $.netclass_definition,
        $.bom_definition,
      ),

    // ---- use

    // lenient: `*` and `{...}` are accepted anywhere after `::`
    use_declaration: ($) =>
      seq(
        'use',
        $._segment,
        repeat(seq('::', choice($._segment, alias('*', $.glob), $.use_list))),
        optional(seq('as', field('alias', $.identifier))),
        ';',
      ),
    use_list: ($) => seq('{', commaSep($.use_item), '}'),
    use_item: ($) => seq(field('name', $._segment), optional(seq('as', field('alias', $.identifier)))),

    _segment: ($) => choice($.identifier, $.string, alias('kicad', $.identifier), alias('std', $.identifier)),
    path: ($) => seq($._segment, repeat(seq('::', $._segment))),

    // ---- part

    part_definition: ($) =>
      seq(
        'part',
        field('name', $.identifier),
        '=',
        field('base', choice($.kicad_symbol, $.path)),
        field('body', $.part_body),
      ),
    kicad_symbol: ($) => seq('kicad', $.string),
    part_body: ($) =>
      seq(
        '{',
        repeat(
          choice(
            $.pin_declaration,
            $.pins_declaration,
            $.alias_declaration,
            $.dir_declaration,
            $.domain_declaration,
            $.swappable_declaration,
            $.iface_declaration,
            $.ends_declaration,
            $.polarized_declaration,
            $.field_assignment,
          ),
        ),
        '}',
      ),
    voltage_lit: ($) => seq(optional(choice('+', '-')), $.number),
    voltage_range: ($) => seq('@', $.voltage_lit, optional(seq('..', $.voltage_lit))),
    net_spec: ($) =>
      seq('@', choice(seq($.voltage_lit, optional(seq('..', $.voltage_lit))), field('class', $.path))),
    pin_declaration: ($) =>
      seq(
        'pin',
        field('name', $._pin),
        '=',
        commaSep1($._pin),
        optional($.voltage_range),
        ':',
        field('direction', $.direction),
        ';',
      ),
    pins_declaration: ($) =>
      seq('pins', commaSep1($._pin), optional($.voltage_range), ':', field('direction', $.direction), ';'),
    alias_declaration: ($) =>
      seq(
        'alias',
        commaSep1($._pin),
        '=',
        field('target', $._pin),
        optional($.voltage_range),
        optional(seq(':', field('direction', $.direction))),
        ';',
      ),
    dir_declaration: ($) =>
      seq(
        'dir',
        commaSep1($._pin),
        choice(
          seq($.voltage_range, optional(seq(':', field('direction', $.direction)))),
          seq(':', field('direction', $.direction)),
        ),
        ';',
      ),
    domain_declaration: ($) => seq('domain', field('supply', $._pin), ':', commaSep1($._pin), ';'),
    swappable_declaration: ($) => seq('swappable', '(', commaSep1($._pin), ')', ';'),
    iface_declaration: ($) =>
      seq(
        'iface',
        field('name', $.identifier),
        optional($.array_size),
        repeat($.net_spec),
        optional(seq(':', field('type', $.path))),
        '=',
        $.iface_group,
        ';',
      ),
    iface_group: ($) => seq('(', commaSep(choice($._iface_val, $.signal_mapping)), ')'),
    _iface_val: ($) => choice($._pin, $.iface_group),
    signal_target: ($) =>
      seq(
        field('signal', $.identifier),
        repeat(choice(seq('.', field('signal', $.identifier)), $.array_size)),
      ),
    signal_mapping: ($) => seq($.signal_target, '=', $._iface_val),
    ends_declaration: ($) => seq('ends', '=', '(', field('left', $._pin), ',', field('right', $._pin), ')', ';'),
    polarized_declaration: ($) => seq(choice('polarized', 'fitted', 'bom'), '=', field('value', $.identifier), ';'),
    field_assignment: ($) => seq(field('name', choice($.identifier, $.string)), '=', field('value', $._value), ';'),
    _pin: ($) => choice(alias($.identifier, $.pin_name), alias($.string, $.pin_name), alias($.number, $.pin_name)),
    direction: ($) => $.identifier,
    signal_direction: (_) => prec(1, choice(...DIRECTIONS)),

    // ---- interface

    interface_definition: ($) =>
      seq('interface', field('name', $.identifier), '{', repeat($.signal_declaration), '}'),
    signal_declaration: ($) =>
      seq(
        field('name', $.identifier),
        optional($.array_size),
        optional(field('export', $.string)),
        repeat($.net_spec),
        optional(seq(':', choice(field('direction', alias($.signal_direction, $.direction)), field('type', $.path)))),
        ';',
      ),

    // ---- netclass

    netclass_definition: ($) => seq('netclass', field('name', $.identifier), '{', repeat($.field_assignment), '}'),

    // ---- module

    module_definition: ($) =>
      seq('module', field('name', $.identifier), $.ports, optional($.module_ends), field('body', $.block)),
    module_ends: ($) => seq('ends', '(', field('left', $.identifier), ',', field('right', $.identifier), ')'),
    ports: ($) => seq('(', commaSep($.port), ')'),
    port: ($) =>
      choice(
        seq('const', field('name', $.identifier), optional(seq('=', field('default', $._value)))),
        seq(
          field('name', $.identifier),
          optional($.array_size),
          repeat($.net_spec),
          optional(seq(':', field('type', $.path), optional($.array_size))),
        ),
      ),
    block: ($) => seq('{', repeat($._statement), '}'),

    _statement: ($) => choice($.net_declaration, $.nc_statement, $.binding, $.chain_statement),
    net_item: ($) =>
      seq(field('name', $.identifier), optional($.array_size), optional(field('export', $.string)), repeat($.net_spec)),
    net_declaration: ($) =>
      seq('net', commaSep1($.net_item), optional(seq(':', field('type', $.path), optional($.array_size))), ';'),
    nc_statement: ($) => seq('nc', commaSep1($.node), ';'),
    binding: ($) => seq(field('name', $.identifier), optional($.array_size), '=', $.call, ';'),
    chain_statement: ($) => seq($.chain, ';'),

    chain: ($) => seq($._element, repeat(seq(choice('--', '~'), $._element))),
    _element: ($) =>
      choice($.repeat_element, $.branch, $.tuple, $.named_call_ends, $.call_ends, $.named_call, $.call, $.node),
    repeat_element: ($) =>
      prec.right(seq(field('count', choice($.number, $.identifier, $.paren_expression)), '*', $._element)),
    // `Part(...)[p, q]`: the two ends of a two-terminal, the left one first
    call_ends: ($) => seq($.call, $.ends),
    named_call_ends: ($) => seq(field('name', $.identifier), ':', $.call, $.ends),
    ends: ($) => seq('[', field('left', $._pin), ',', field('right', $._pin), ']'),
    branch: ($) => seq('[', $.chain, ']'),
    tuple: ($) => seq('(', $.node, ',', commaSep1($.node), ')'),
    named_call: ($) => seq(field('name', $.identifier), ':', $.call),
    call: ($) => prec(1, seq(field('callee', $.path), $.arguments)),
    arguments: ($) => seq('(', commaSep(choice($.named_argument, $._value)), ')'),
    named_argument: ($) => seq(field('name', $.identifier), '=', field('value', $._value)),

    array_size: ($) => seq('[', $._expr, ']'),
    range_expression: ($) => seq($._expr, choice('..', '..='), $._expr),
    slice_item: ($) => choice($._expr, $.range_expression),
    method_call: ($) => seq('.', field('method', $.identifier), '(', commaSep($._expr), ')'),

    node: ($) =>
      seq(
        field('base', $.identifier),
        repeat(
          choice(
            $.method_call,
            seq('.', field('member', choice($.identifier, $.number))),
            seq('[', field('member', $.string), ']'),
            seq('[', optional(seq('..', ',')), commaSep1($.slice_item), ']'),
          ),
        ),
      ),

    _expr: ($) => choice($.number, $.node, $.unary_expression, $.binary_expression, $.paren_expression),
    unary_expression: ($) => prec(3, seq('-', $._expr)),
    binary_expression: ($) =>
      choice(
        prec.left(2, seq($._expr, choice('*', '/', '%'), $._expr)),
        prec.left(1, seq($._expr, choice('+', '-'), $._expr)),
      ),
    paren_expression: ($) => seq('(', $._expr, ')'),
    array_value: ($) => seq('[', commaSep1($._value), ']'),

    _value: ($) => choice($.string, $.tuple, $.array_value, $._expr),

    // ---- bom (the project's BOM file)

    bom_definition: ($) => seq('bom', '{', repeat($.bom_entry), '}'),
    bom_selector: ($) => seq(field('name', choice($.identifier, $.string)), '=', field('value', $._value)),
    bom_entry: ($) =>
      seq(
        field('part', $.path),
        optional(seq('(', commaSep1(choice($.bom_selector, field('value', $._value))), ')')),
        '{',
        repeat($.field_assignment),
        '}',
      ),

    // ---- tokens (Rust's rules, simplified)

    identifier: (_) => /(r#)?[\p{XID_Start}_][\p{XID_Continue}]*/,
    // value with a unit suffix: 100nF, 4.7k, 3V3, 0R, 1e-3
    number: (_) => /[0-9][0-9_]*(\.[0-9][0-9_]*)?([eE][+-]?[0-9_]+)?[\p{XID_Continue}]*/,
    string: ($) => seq('"', repeat(choice($.escape_sequence, token.immediate(prec(1, /[^"\\]+/)))), token.immediate('"')),
    escape_sequence: (_) => token.immediate(seq('\\', choice(/[^xu]/, /x[0-9a-fA-F]{2}/, /u\{[0-9a-fA-F_]{1,6}\}/))),
    line_comment: (_) => token(seq('//', /[^\n]*/)),
    block_comment: (_) => token(seq('/*', /[^*]*\*+([^/*][^*]*\*+)*/, '/')),
  },
});
