// flow/2.0 参数映射数据层（P2-A）。
//
// 映射永远就是 IR 里的那个 JSON 值：`{"$from": "..."}`、字面量、或算子树。
// 这里不引入第二套序列化，只提供：
//   - 检查器用的构造器（字段/常量/表达式/默认值）；
//   - classify：把一个映射值折成检查器要显示的形状；
//   - validate：按目标 schema 做类型/必填校验，issue 路径精确到字段。
//
// 类型系统是 JSON Schema 的编辑器子集：type / enum / properties / required /
// items / additionalProperties / oneOf / anyOf。后端 flow validate 仍是权威；
// 这里只做“不手写 JSON 时能立刻指出哪个字段不对”。
(function (global) {
  'use strict';

  var COMPARISONS = ['$eq', '$ne', '$lt', '$le', '$gt', '$ge'];
  var LOGIC = ['$and', '$or', '$not'];
  var ARITHMETIC = ['$add', '$sub', '$mul', '$div', '$mod'];
  var ROOTS = ['input', 'params', 'const', 'nodes', 'reply', 'frame'];

  var isObject = global.FlowV4Util.isObject;
  var clone = global.FlowV4Util.clone;

  function isOperatorName(key) {
    return typeof key === 'string' && key.charAt(0) === '$';
  }

  function operatorNamesIn(value) {
    if (!isObject(value)) return [];
    return Object.keys(value).filter(isOperatorName);
  }

  // v4 文法：单键且键以 $ 开头才是算子；多键时出现 $ 键按文档错误处理。
  function operatorOf(value) {
    if (!isObject(value)) return null;
    var names = operatorNamesIn(value);
    if (!names.length) return null;
    // v4 文法要求算子对象只能有一个键；`extra` 这种非 $ 键也算多键。
    return { name: names[0], arity: Object.keys(value).length };
  }

  function field(pointer) {
    return { $from: String(pointer) };
  }

  function exists(pointer) {
    return { $exists: String(pointer) };
  }

  function constant(value) {
    return clone(value);
  }

  function withDefault(value, fallback) {
    return { $default: [clone(value), clone(fallback)] };
  }

  function classify(value) {
    var operator = operatorOf(value);
    if (!operator) return { kind: 'constant' };
    if (operator.arity !== 1) return { kind: 'operator', operator: operator.name, invalid: true };
    if (operator.name === '$from') return { kind: 'field', pointer: value.$from };
    if (operator.name === '$exists') return { kind: 'exists', pointer: value.$exists };
    return { kind: 'expression', operator: operator.name, value: value };
  }

  function unescapeToken(token) {
    return String(token).replace(/~1/g, '/').replace(/~0/g, '~');
  }

  function pointerTokens(pointer) {
    if (typeof pointer !== 'string' || pointer === '' || pointer.charAt(0) !== '/') {
      return null;
    }
    return pointer
      .split('/')
      .slice(1)
      .map(unescapeToken);
  }

  function typeOfSchema(schema) {
    if (!schema || typeof schema !== 'object') return 'any';
    var type = schema.type;
    if (Array.isArray(type)) {
      var concrete = type.filter(function (item) {
        return item !== 'null';
      });
      if (concrete.length === 1) return concrete[0];
      return concrete.length ? 'any' : 'null';
    }
    return typeof type === 'string' ? type : 'any';
  }

  // 沿 schema 走到 pointer 的终点；返回 {schema, missing}。
  function schemaAt(root, tokens) {
    var schema = root;
    for (var index = 0; index < tokens.length; index += 1) {
      if (!schema || typeof schema !== 'object') return { schema: {}, missing: false };
      var token = tokens[index];
      var branches = schema.oneOf || schema.anyOf;
      if (Array.isArray(branches) && branches.length) {
        var resolved = null;
        for (var branch = 0; branch < branches.length; branch += 1) {
          var attempt = schemaAt(branches[branch], tokens.slice(index));
          if (!attempt.missing) {
            resolved = attempt;
            break;
          }
        }
        return resolved || { schema: {}, missing: false };
      }
      var properties = schema.properties;
      if (properties && Object.prototype.hasOwnProperty.call(properties, token)) {
        schema = properties[token];
        continue;
      }
      if (schema.items) {
        schema = schema.items;
        continue;
      }
      if (schema.additionalProperties && typeof schema.additionalProperties === 'object') {
        schema = schema.additionalProperties;
        continue;
      }
      if (properties || schema.additionalProperties === false) {
        return { schema: {}, missing: true };
      }
      return { schema: {}, missing: false };
    }
    return { schema: schema || {}, missing: false };
  }

  function pointerSchema(pointer, context) {
    var tokens = pointerTokens(pointer);
    if (!tokens || !tokens.length) {
      return { schema: {}, issues: [pointerIssue('pointer 必须以 / 开头的 JSON Pointer', context)] };
    }
    var rootName = tokens[0];
    if (ROOTS.indexOf(rootName) < 0) {
      return {
        schema: {},
        issues: [pointerIssue('不认识的路径根 ' + rootName + '（可用：' + ROOTS.join(', ') + '）', context)]
      };
    }
    if (rootName === 'nodes') {
      var ids = (context && context.nodeIds) || [];
      if (tokens.length < 3 || tokens[2] !== 'out') {
        return {
          schema: {},
          issues: [pointerIssue('/nodes 只能是 /nodes/<id>/out/...', context)]
        };
      }
      if (ids.indexOf(tokens[1]) < 0) {
        return {
          schema: {},
          issues: [pointerIssue('节点 ' + tokens[1] + ' 不存在', context)]
        };
      }
    }
    var rootSchema = context && context.roots ? context.roots[rootName] : null;
    if (!context || !context.roots || context.roots[rootName] === undefined) {
      return {
        schema: {},
        issues: [pointerIssue('/' + rootName + ' 不在此映射作用域', context)]
      };
    }
    var walked = schemaAt(rootSchema, tokens.slice(1));
    if (walked.missing) {
      return {
        schema: {},
        issues: [pointerIssue('路径 ' + pointer + ' 在目标 schema 里不存在', context)]
      };
    }
    return { schema: walked.schema, issues: [] };
  }

  function pointerIssue(detail, context) {
    return {
      path: (context && context.path) || '',
      code: 'editor.mapping.pointer',
      detail: detail
    };
  }

  function joinPath(path, segment) {
    if (segment === undefined || segment === null || segment === '') return path;
    var suffix = Array.isArray(segment) ? segment.map(String).join('/') : String(segment);
    return path ? path + '/' + suffix : String(suffix);
  }

  function withPath(context, segment) {
    return Object.assign({}, context || {}, { path: joinPath(context && context.path, segment) });
  }

  function issue(code, detail, path) {
    return global.FlowV4Util.issue(path || '', code, detail);
  }

  function compatible(actual, expected) {
    if (!expected || expected === 'any' || actual === 'any') return true;
    var list = Array.isArray(expected) ? expected : [expected];
    if (list.indexOf('any') >= 0) return true;
    if (actual === 'integer' && list.indexOf('number') >= 0) return true;
    if (actual === 'number' && list.indexOf('integer') >= 0) return false;
    return list.indexOf(actual) >= 0;
  }

  function checkType(actual, schema, path) {
    if (!schema || typeof schema !== 'object') return [];
    if (schema.enum && actual === 'any') return [];
    if (!schema.type) return [];
    if (compatible(actual, schema.type)) return [];
    return [
      issue(
        'editor.mapping.type',
        '期望 ' + JSON.stringify(schema.type) + '，实际是 ' + actual,
        path
      )
    ];
  }

  function literalType(value) {
    if (value === null) return 'null';
    if (Array.isArray(value)) return 'array';
    switch (typeof value) {
      case 'boolean':
        return 'boolean';
      case 'number':
        return Number.isInteger(value) ? 'integer' : 'number';
      case 'string':
        return 'string';
      case 'object':
        return 'object';
      default:
        return 'any';
    }
  }

  function unionType(left, right) {
    if (!left || left === 'any') return 'any';
    if (!right || right === 'any') return 'any';
    if (left === right) return left;
    var numeric = { integer: true, number: true };
    if (numeric[left] && numeric[right]) return 'number';
    return 'any';
  }

  // 返回 {type, issues}；type 为 'any' 表示无法判定（不报类型错）。
  function infer(value, context) {
    var operator = operatorOf(value);
    if (!operator) {
      if (Array.isArray(value)) {
        return { type: 'array', issues: inferSyntaxOnly(value, context) };
      }
      if (isObject(value)) {
        return { type: 'object', issues: inferSyntaxOnly(value, context) };
      }
      return { type: literalType(value), issues: [] };
    }
    if (operator.arity !== 1) {
      return {
        type: 'any',
        issues: [
          issue(
            'editor.mapping.operator',
            '算子 ' + operator.name + ' 必须是单键对象',
            (context && context.path) || ''
          )
        ]
      };
    }
    return inferOperator(operator.name, value[operator.name], context);
  }

  // 字面量容器里仍可能嵌表达式；只做语法/指针检查，不猜整块类型。
  function inferSyntaxOnly(value, context) {
    var found = [];
    if (Array.isArray(value)) {
      value.forEach(function (item, index) {
        if (isObject(item) && operatorNamesIn(item).length) {
          found = found.concat(infer(item, withPath(context, String(index))).issues);
        } else if (isObject(item) || Array.isArray(item)) {
          found = found.concat(inferSyntaxOnly(item, withPath(context, String(index))));
        }
      });
      return found;
    }
    Object.keys(value).forEach(function (key) {
      var item = value[key];
      if (isObject(item) && operatorNamesIn(item).length) {
        found = found.concat(infer(item, withPath(context, key)).issues);
      } else if (isObject(item) || Array.isArray(item)) {
        found = found.concat(inferSyntaxOnly(item, withPath(context, key)));
      }
    });
    return found;
  }

  function operandArray(operand, arity, name, context) {
    if (!Array.isArray(operand) || operand.length !== arity) {
      return {
        issues: [
          issue(
            'editor.mapping.operator',
            name + ' 需要 ' + arity + ' 个操作数的数组',
            (context && context.path) || ''
          )
        ]
      };
    }
    return { operand: operand };
  }

  function inferOperator(name, operand, context) {
    var path = (context && context.path) || '';
    if (['$map', '$filter', '$reduce', '$flatten', '$join', '$concat'].indexOf(name) >= 0) {
      // 集合算子的逐项类型由 Rust 引擎与运行期决定；编辑器只认形状，不误报未知算子。
      if (!Array.isArray(operand) && name !== '$flatten') {
        return { type: 'any', issues: [issue('editor.mapping.operator', name + ' 的操作数必须是数组', path)] };
      }
      return { type: 'any', issues: [] };
    }
    if (name === '$split') {
      var splitParts = operandArray(operand, 2, '$split', context);
      if (splitParts.issues) return { type: 'array', issues: splitParts.issues };
      var splitIssues = infer(operand[0], withPath(context, '$split/0'))
        .issues
        .concat(infer(operand[1], withPath(context, '$split/1')).issues);
      return { type: 'array', issues: splitIssues };
    }
    if (name === '$number') {
      var numberOperand = infer(operand, withPath(context, '$number'));
      return { type: 'number', issues: numberOperand.issues };
    }
    if (name === '$from') {
      if (typeof operand !== 'string') {
        return { type: 'any', issues: [issue('editor.mapping.operator', '$from 需要 JSON Pointer 字符串', path)] };
      }
      var pointer = pointerSchema(operand, withPath(context, '$from'));
      return { type: typeOfSchema(pointer.schema), issues: pointer.issues };
    }
    if (name === '$exists') {
      if (typeof operand !== 'string') {
        return { type: 'boolean', issues: [issue('editor.mapping.operator', '$exists 需要 JSON Pointer 字符串', path)] };
      }
      var existsPointer = pointerSchema(operand, withPath(context, '$exists'));
      return { type: 'boolean', issues: existsPointer.issues };
    }
    if (name === '$len') {
      var lenOperand = infer(operand, withPath(context, '$len'));
      var lenType = lenOperand.type;
      var lenIssues = lenOperand.issues;
      if (!(lenType === 'array' || lenType === 'string' || lenType === 'any')) {
        lenIssues.push(issue('editor.mapping.type', '$len 只支持数组/字符串', joinPath(path, '$len')));
      }
      return { type: 'integer', issues: lenIssues };
    }
    if (name === '$if') {
      var ifParts = operandArray(operand, 3, '$if', context);
      if (ifParts.issues) return { type: 'any', issues: ifParts.issues };
      var condition = infer(operand[0], withPath(context, '$if/0'));
      var thenValue = infer(operand[1], withPath(context, '$if/1'));
      var elseValue = infer(operand[2], withPath(context, '$if/2'));
      var ifIssues = condition.issues
        .concat(checkType(condition.type, { type: 'boolean' }, joinPath(path, '$if/0')))
        .concat(thenValue.issues)
        .concat(elseValue.issues);
      return { type: unionType(thenValue.type, elseValue.type), issues: ifIssues };
    }
    if (name === '$default') {
      var defaultParts = operandArray(operand, 2, '$default', context);
      if (defaultParts.issues) return { type: 'any', issues: defaultParts.issues };
      var primary = infer(operand[0], withPath(context, '$default/0'));
      var fallback = infer(operand[1], withPath(context, '$default/1'));
      return {
        type: unionType(primary.type, fallback.type),
        issues: primary.issues.concat(fallback.issues)
      };
    }
    if (COMPARISONS.indexOf(name) >= 0) {
      var compareParts = operandArray(operand, 2, name, context);
      if (compareParts.issues) return { type: 'boolean', issues: compareParts.issues };
      var left = infer(operand[0], withPath(context, name + '/0'));
      var right = infer(operand[1], withPath(context, name + '/1'));
      var compareIssues = left.issues.concat(right.issues);
      if (name !== '$eq' && name !== '$ne') {
        [left, right].forEach(function (side, index) {
          if (!(side.type === 'number' || side.type === 'integer' || side.type === 'string' || side.type === 'any')) {
            compareIssues.push(
              issue('editor.mapping.type', name + ' 只比较数字或字符串', joinPath(path, name + '/' + index))
            );
          }
        });
      }
      return { type: 'boolean', issues: compareIssues };
    }
    if (LOGIC.indexOf(name) >= 0) {
      var logicOperands = name === '$not' ? [operand] : operand;
      if (!Array.isArray(logicOperands) || !logicOperands.length) {
        return {
          type: 'boolean',
          issues: [issue('editor.mapping.operator', name + ' 需要非空操作数数组', path)]
        };
      }
      if (name === '$not' && logicOperands.length !== 1) {
        return {
          type: 'boolean',
          issues: [issue('editor.mapping.operator', '$not 需要一个操作数', path)]
        };
      }
      var logicIssues = [];
      logicOperands.forEach(function (item, index) {
        var inferred = infer(item, withPath(context, name + '/' + index));
        logicIssues = logicIssues.concat(inferred.issues);
        logicIssues = logicIssues.concat(
          checkType(inferred.type, { type: 'boolean' }, joinPath(path, name + '/' + index))
        );
      });
      return { type: 'boolean', issues: logicIssues };
    }
    if (ARITHMETIC.indexOf(name) >= 0) {
      var arithmeticParts = operandArray(operand, 2, name, context);
      if (arithmeticParts.issues) return { type: 'number', issues: arithmeticParts.issues };
      var arithmeticIssues = [];
      [0, 1].forEach(function (index) {
        var side = infer(operand[index], withPath(context, name + '/' + index));
        arithmeticIssues = arithmeticIssues.concat(side.issues);
        if (!(side.type === 'number' || side.type === 'integer' || side.type === 'any')) {
          arithmeticIssues.push(
            issue('editor.mapping.type', name + ' 需要数字操作数', joinPath(path, name + '/' + index))
          );
        }
      });
      return { type: 'number', issues: arithmeticIssues };
    }
    return {
      type: 'any',
      issues: [issue('editor.mapping.operator', '不认识的算子 ' + name, path)]
    };
  }

  // $if / $default 的每个值分支都要满足目标 schema；只看联合类型会把
  // 「一个分支合法、另一个分支非法」放过去。
  function branchType(value, schema, context, segment, path) {
    var inferred = infer(value, withPath(context, segment));
    return checkType(inferred.type, schema, joinPath(path, segment));
  }

  // 按目标 schema 校验一个映射值。`context` 的 roots 提供 /input、/params、
  // /const、/nodes、/reply 终点 schema；没有 schema 时只查表达式语法/指针。
  function validate(value, schema, context) {
    var path = (context && context.path) || '';
    if (!schema || typeof schema !== 'object') {
      return infer(value, withPath(context, '')).issues;
    }
    var operator = operatorOf(value);
    if (operator) {
      var inferred = infer(value, withPath(context, ''));
      var operatorIssues = inferred.issues.concat(checkType(inferred.type, schema, path));
      if (operator.arity === 1 && operator.name === '$default' && Array.isArray(value.$default) && value.$default.length === 2) {
        operatorIssues = operatorIssues
          .concat(branchType(value.$default[0], schema, context, '$default/0', path))
          .concat(branchType(value.$default[1], schema, context, '$default/1', path));
      }
      if (operator.arity === 1 && operator.name === '$if' && Array.isArray(value.$if) && value.$if.length === 3) {
        operatorIssues = operatorIssues
          .concat(branchType(value.$if[1], schema, context, '$if/1', path))
          .concat(branchType(value.$if[2], schema, context, '$if/2', path));
      }
      return operatorIssues;
    }
    var names = isObject(value) ? operatorNamesIn(value) : [];
    if (names.length) {
      // 对象里混了 $ 键但不是单键算子：文档形状错误。
      return [
        issue(
          'editor.mapping.operator',
          '对象里出现 $ 键时必须整体是单键算子，收到 ' + names.join(', '),
          path
        )
      ];
    }
    if (schema.type === 'object' || schema.properties) {
      if (!isObject(value)) {
        return checkType(literalType(value), schema, path);
      }
      var issues = [];
      (schema.required || []).forEach(function (key) {
        if (!Object.prototype.hasOwnProperty.call(value, key)) {
          issues.push(issue('editor.mapping.required', '缺少必填字段 ' + key, joinPath(path, key)));
        }
      });
      Object.keys(value).forEach(function (key) {
        var childPath = joinPath(path, key);
        if (schema.properties && Object.prototype.hasOwnProperty.call(schema.properties, key)) {
          issues = issues.concat(validate(value[key], schema.properties[key], withPath(context, key)));
        } else if (schema.additionalProperties === false) {
          issues.push(issue('editor.mapping.unknown', 'schema 不接受字段 ' + key, childPath));
        } else if (isObject(value[key]) || Array.isArray(value[key])) {
          issues = issues.concat(validate(value[key], null, withPath(context, key)));
        }
      });
      return issues;
    }
    if (schema.type === 'array' && Array.isArray(value)) {
      var arrayIssues = [];
      value.forEach(function (item, index) {
        arrayIssues = arrayIssues.concat(
          validate(item, schema.items || null, withPath(context, String(index)))
        );
      });
      return arrayIssues;
    }
    var scalar = infer(value, withPath(context, ''));
    var scalarIssues = scalar.issues.concat(checkType(scalar.type, schema, path));
    if (schema.enum && !isObject(value) && !Array.isArray(value)) {
      var allowed = schema.enum.some(function (candidate) {
        return JSON.stringify(candidate) === JSON.stringify(value);
      });
      if (!allowed) {
        scalarIssues.push(
          issue('editor.mapping.enum', '只能是 ' + JSON.stringify(schema.enum), path)
        );
      }
    }
    return scalarIssues;
  }

  global.FlowV4Mapping = {
    field: field,
    exists: exists,
    constant: constant,
    withDefault: withDefault,
    classify: classify,
    compatible: compatible,
    literalType: literalType,
    infer: infer,
    validate: validate
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
