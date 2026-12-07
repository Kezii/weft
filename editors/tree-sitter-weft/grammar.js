/**
 * Tree-sitter grammar for weft (.weft), the v0 language of weft/src/parse.rs.
 *
 * It is for editors (highlighting, brackets, indentation, outline): it is
 * deliberately lenient, and the compiler stays the reference for what is
 * valid. Keep it in step with the grammar comment at the top of parse.rs.
 */

const commaSep1 = (rule) => seq(rule, repeat(seq(',', rule)), optional(','));
const commaSep = (rule) => optional(commaSep1(rule));

module.exports = grammar({
  name: 'weft',

  extras: ($) => [/\s/, $.line_comment, $.block_comment],

  word: ($) => $.identifier,

  rules: {
    source_file: ($) => repeat($._item),

    _item: ($) => choice($.use_declaration, $.part_definition, $.interface_definition, $.module_definition, $.bom_definition),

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
      seq('{', repeat(choice($.pin_declaration, $.pins_declaration, $.iface_declaration, $.ends_declaration, $.polarized_declaration, $.field_assignment)), '}'),
    pin_declaration: ($) =>
      seq('pin', field('name', $._pin), '=', commaSep1($._pin), ':', field('direction', $.direction), ';'),
    pins_declaration: ($) => seq('pins', commaSep1($._pin), ':', field('direction', $.direction), ';'),
    iface_declaration: ($) =>
      seq(
        'iface',
        field('name', $.identifier),
        ':',
        field('type', $.path),
        '=',
        '(',
        commaSep(choice($._pin, $.signal_mapping)),
        ')',
        ';',
      ),
    signal_mapping: ($) => seq(field('signal', $.identifier), '=', $._pin),
    ends_declaration: ($) => seq('ends', '=', '(', field('left', $._pin), ',', field('right', $._pin), ')', ';'),
    polarized_declaration: ($) => seq('polarized', '=', field('value', $.identifier), ';'),
    field_assignment: ($) => seq(field('name', choice($.identifier, $.string)), '=', field('value', $._value), ';'),
    _pin: ($) => choice(alias($.identifier, $.pin_name), alias($.string, $.pin_name), alias($.number, $.pin_name)),
    direction: ($) => $.identifier,

    // ---- interface

    interface_definition: ($) =>
      seq('interface', field('name', $.identifier), '{', repeat($.signal_declaration), '}'),
    signal_declaration: ($) =>
      seq(field('name', $.identifier), optional(seq(':', field('direction', $.direction))), ';'),

    // ---- module

    module_definition: ($) =>
      seq('module', field('name', $.identifier), $.ports, field('body', $.block)),
    ports: ($) => seq('(', commaSep($.port), ')'),
    port: ($) => seq(field('name', $.identifier), optional(seq(':', field('type', $.path)))),
    block: ($) => seq('{', repeat($._statement), '}'),

    _statement: ($) => choice($.net_declaration, $.nc_statement, $.binding, $.chain_statement),
    net_declaration: ($) => seq('net', commaSep1(field('name', $.identifier)), optional(seq(':', field('type', $.path))), ';'),
    nc_statement: ($) => seq('nc', commaSep1($.node), ';'),
    binding: ($) => seq(field('name', $.identifier), '=', $.call, ';'),
    chain_statement: ($) => seq($.chain, ';'),

    chain: ($) => seq($._element, repeat(seq(choice('--', '~'), $._element))),
    _element: ($) => choice($.branch, $.tuple, $.named_call_ends, $.call_ends, $.named_call, $.call, $.node),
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

    node: ($) =>
      seq(
        field('base', $.identifier),
        repeat(choice(seq('.', field('member', choice($.identifier, $.number))), seq('[', field('member', $.string), ']'))),
      ),

    _value: ($) => choice($.string, $.number, $.negative_number, $.node, $.tuple),
    negative_number: ($) => seq('-', $.number),

    // ---- bom (the project's BOM file)

    bom_definition: ($) => seq('bom', '{', repeat($.bom_entry), '}'),
    bom_entry: ($) =>
      seq(field('part', $.path), optional(seq('(', field('value', $._value), ')')), '{', repeat($.field_assignment), '}'),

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
