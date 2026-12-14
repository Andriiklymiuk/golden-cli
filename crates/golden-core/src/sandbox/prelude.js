// golden-core JS prelude. Provides the pm.test runtime and a Chai-BDD subset for
// pm.expect. Native bindings (pm.response/request/environment/... and __pm_record)
// are injected from Rust BEFORE this prelude is evaluated.

(function () {
  // ---- atob / btoa (base64 over latin1); quickjs ships neither ------------
  (function () {
    var T = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
    if (typeof globalThis.btoa === 'undefined') {
      globalThis.btoa = function (s) {
        s = String(s);
        var out = '', i = 0;
        for (; i + 2 < s.length; i += 3) {
          var n = (s.charCodeAt(i) << 16) | (s.charCodeAt(i + 1) << 8) | s.charCodeAt(i + 2);
          out += T[(n >> 18) & 63] + T[(n >> 12) & 63] + T[(n >> 6) & 63] + T[n & 63];
        }
        var rem = s.length - i;
        if (rem === 1) {
          var a = s.charCodeAt(i) << 16;
          out += T[(a >> 18) & 63] + T[(a >> 12) & 63] + '==';
        } else if (rem === 2) {
          var b = (s.charCodeAt(i) << 16) | (s.charCodeAt(i + 1) << 8);
          out += T[(b >> 18) & 63] + T[(b >> 12) & 63] + T[(b >> 6) & 63] + '=';
        }
        return out;
      };
    }
    if (typeof globalThis.atob === 'undefined') {
      globalThis.atob = function (b) {
        b = String(b).replace(/=+$/, '');
        var out = '', bits = 0, val = 0;
        for (var i = 0; i < b.length; i++) {
          var idx = T.indexOf(b.charAt(i));
          if (idx === -1) continue;
          val = (val << 6) | idx; bits += 6;
          if (bits >= 8) { bits -= 8; out += String.fromCharCode((val >> bits) & 0xff); }
        }
        return out;
      };
    }
  })();

  // ---- pm.test -------------------------------------------------------------
  // __pm_record(name, passed, error|null) is a native fn that pushes into the
  // Rust-side collector.
  pm.test = function (name, fn) {
    try {
      fn();
      __pm_record(String(name), true, null);
    } catch (e) {
      var msg = (e && e.message != null) ? String(e.message) : String(e);
      __pm_record(String(name), false, msg);
    }
  };

  // ---- pm.expect backed by bundled chai 4.4.1 (spike-validated under rquickjs).
  // chai.js is prepended to the prelude at build time via include_str! concat.
  pm.expect = chai.expect;

  // ---- Register Postman-style .to.have.status(n) chai plugin ----------------
  // Stock chai 4.4.1 has no .status assertion; Postman adds it via chai.use().
  // The subject of pm.response.to is pm.response (has a .code property).
  chai.use(function (ch, utils) {
    ch.Assertion.addMethod('status', function (expected) {
      var obj = this._obj;
      var actual = (obj && typeof obj === 'object' && 'code' in obj) ? obj.code : obj;
      this.assert(
        actual === expected,
        'expected response to have status #{exp} but got #{act}',
        'expected response not to have status #{exp}',
        expected,
        actual
      );
    });

    function isResponse(obj) {
      return obj && typeof obj === 'object' && 'code' in obj && typeof obj.text === 'function';
    }

    // Postman status-class getters: pm.response.to.be.ok / .success / .notFound ...
    var classes = {
      info: function (c) { return c >= 100 && c < 200; },
      success: function (c) { return c >= 200 && c < 300; },
      redirection: function (c) { return c >= 300 && c < 400; },
      clientError: function (c) { return c >= 400 && c < 500; },
      serverError: function (c) { return c >= 500 && c < 600; },
      error: function (c) { return c >= 400 && c < 600; },
      accepted: function (c) { return c === 202; },
      badRequest: function (c) { return c === 400; },
      unauthorized: function (c) { return c === 401; },
      forbidden: function (c) { return c === 403; },
      notFound: function (c) { return c === 404; },
      rateLimited: function (c) { return c === 429; }
    };
    Object.keys(classes).forEach(function (name) {
      ch.Assertion.addProperty(name, function () {
        var code = this._obj && this._obj.code;
        this.assert(
          classes[name](code),
          'expected response to be ' + name + ' but got ' + code,
          'expected response not to be ' + name + ' but got ' + code
        );
      });
    });
    // chai's own `ok` is plain truthiness; on a response Postman means "status 200".
    ch.Assertion.overwriteProperty('ok', function (_super) {
      return function () {
        if (!isResponse(this._obj)) return _super.call(this);
        var code = this._obj.code;
        this.assert(
          code === 200,
          'expected response to have status 200 but got ' + code,
          'expected response not to have status 200'
        );
      };
    });

    ch.Assertion.addMethod('header', function (name, expected) {
      var actual = this._obj.headers.get(name);
      this.assert(
        actual !== undefined,
        'expected response to have header ' + name,
        'expected response not to have header ' + name
      );
      if (arguments.length > 1) {
        this.assert(
          actual === expected,
          'expected header ' + name + ' to be #{exp} but got #{act}',
          'expected header ' + name + ' not to be #{exp}',
          expected,
          actual
        );
      }
    });

    ch.Assertion.addMethod('body', function (expected) {
      var text = this._obj.text();
      if (arguments.length === 0) {
        this.assert(text.length > 0, 'expected response to have a body', 'expected response not to have a body');
      } else if (expected instanceof RegExp) {
        this.assert(expected.test(text), 'expected response body to match ' + expected, 'expected response body not to match ' + expected);
      } else {
        this.assert(text === expected, 'expected response body to be #{exp} but got #{act}', 'expected response body not to be #{exp}', expected, text);
      }
    });

    ch.Assertion.addMethod('jsonBody', function () {
      var parsed = true;
      try { JSON.parse(this._obj.text()); } catch (e) { parsed = false; }
      this.assert(parsed, 'expected response body to be valid JSON', 'expected response body not to be valid JSON');
    });

    ch.Assertion.addMethod('jsonSchema', function (schema) {
      var data = isResponse(this._obj) ? JSON.parse(this._obj.text()) : this._obj;
      var errors = validateSchema(schema, data, '$', schema);
      this.assert(
        errors.length === 0,
        'expected data to satisfy schema but found: ' + errors.slice(0, 5).join('; '),
        'expected data not to satisfy schema'
      );
    });
  });

  // ---- JSON Schema (the draft-07 subset real collections use) ---------------
  // Unknown keywords are ignored, as the spec says; a $ref that cannot be
  // resolved is an error so a schema never passes by accident.
  function typeOf(v) {
    if (v === null) return 'null';
    if (Array.isArray(v)) return 'array';
    if (typeof v === 'number') return (isFinite(v) && Math.floor(v) === v) ? 'integer' : 'number';
    return typeof v;
  }

  function matchesType(v, t) {
    var actual = typeOf(v);
    return actual === t || (t === 'number' && actual === 'integer');
  }

  function deepEqual(a, b) {
    return JSON.stringify(a) === JSON.stringify(b);
  }

  function resolveRef(ref, root) {
    if (typeof ref !== 'string' || ref.charAt(0) !== '#') return undefined;
    var node = root;
    var parts = ref.slice(1).split('/');
    for (var i = 0; i < parts.length; i++) {
      if (parts[i] === '') continue;
      var key = parts[i].replace(/~1/g, '/').replace(/~0/g, '~');
      if (node === null || typeof node !== 'object' || !(key in node)) return undefined;
      node = node[key];
    }
    return node;
  }

  function validateSchema(schema, data, path, root) {
    var errors = [];
    if (schema === true || schema === undefined || schema === null) return errors;
    if (schema === false) return [path + ' is not allowed'];
    if (typeof schema !== 'object') return errors;
    var i, key;

    if (schema.$ref !== undefined) {
      var target = resolveRef(schema.$ref, root);
      if (target === undefined) return [path + ' uses unresolved $ref ' + schema.$ref];
      return validateSchema(target, data, path, root);
    }

    if (schema.type !== undefined) {
      var types = Array.isArray(schema.type) ? schema.type : [schema.type];
      var ok = false;
      for (i = 0; i < types.length; i++) if (matchesType(data, types[i])) ok = true;
      if (!ok) errors.push(path + ' should be ' + types.join('|') + ' but is ' + typeOf(data));
    }
    if (schema.enum !== undefined) {
      var found = false;
      for (i = 0; i < schema.enum.length; i++) if (deepEqual(schema.enum[i], data)) found = true;
      if (!found) errors.push(path + ' should be one of ' + JSON.stringify(schema.enum));
    }
    if (schema.const !== undefined && !deepEqual(schema.const, data)) {
      errors.push(path + ' should equal ' + JSON.stringify(schema.const));
    }

    if (typeof data === 'number') {
      if (schema.minimum !== undefined && data < schema.minimum) errors.push(path + ' should be >= ' + schema.minimum);
      if (schema.maximum !== undefined && data > schema.maximum) errors.push(path + ' should be <= ' + schema.maximum);
      if (typeof schema.exclusiveMinimum === 'number' && data <= schema.exclusiveMinimum) errors.push(path + ' should be > ' + schema.exclusiveMinimum);
      if (typeof schema.exclusiveMaximum === 'number' && data >= schema.exclusiveMaximum) errors.push(path + ' should be < ' + schema.exclusiveMaximum);
      if (schema.multipleOf !== undefined && Math.abs(data / schema.multipleOf - Math.round(data / schema.multipleOf)) > 1e-9) {
        errors.push(path + ' should be a multiple of ' + schema.multipleOf);
      }
    }

    if (typeof data === 'string') {
      if (schema.minLength !== undefined && data.length < schema.minLength) errors.push(path + ' should have at least ' + schema.minLength + ' characters');
      if (schema.maxLength !== undefined && data.length > schema.maxLength) errors.push(path + ' should have at most ' + schema.maxLength + ' characters');
      if (schema.pattern !== undefined && !(new RegExp(schema.pattern)).test(data)) errors.push(path + ' should match ' + schema.pattern);
    }

    if (Array.isArray(data)) {
      if (schema.minItems !== undefined && data.length < schema.minItems) errors.push(path + ' should have at least ' + schema.minItems + ' items');
      if (schema.maxItems !== undefined && data.length > schema.maxItems) errors.push(path + ' should have at most ' + schema.maxItems + ' items');
      if (schema.uniqueItems) {
        var seen = {};
        for (i = 0; i < data.length; i++) {
          var sig = JSON.stringify(data[i]);
          if (seen[sig]) { errors.push(path + ' should have unique items'); break; }
          seen[sig] = true;
        }
      }
      if (Array.isArray(schema.items)) {
        for (i = 0; i < data.length; i++) {
          var sub = i < schema.items.length ? schema.items[i] : schema.additionalItems;
          errors = errors.concat(validateSchema(sub, data[i], path + '[' + i + ']', root));
        }
      } else if (schema.items !== undefined) {
        for (i = 0; i < data.length; i++) {
          errors = errors.concat(validateSchema(schema.items, data[i], path + '[' + i + ']', root));
        }
      }
      if (schema.contains !== undefined) {
        var any = false;
        for (i = 0; i < data.length; i++) if (validateSchema(schema.contains, data[i], path, root).length === 0) any = true;
        if (!any) errors.push(path + ' should contain a matching item');
      }
    }

    if (typeOf(data) === 'object') {
      var keys = Object.keys(data);
      var props = schema.properties || {};
      var patterns = schema.patternProperties || {};
      if (Array.isArray(schema.required)) {
        for (i = 0; i < schema.required.length; i++) {
          if (!(schema.required[i] in data)) errors.push(path + ' should have property ' + schema.required[i]);
        }
      }
      if (schema.minProperties !== undefined && keys.length < schema.minProperties) errors.push(path + ' should have at least ' + schema.minProperties + ' properties');
      if (schema.maxProperties !== undefined && keys.length > schema.maxProperties) errors.push(path + ' should have at most ' + schema.maxProperties + ' properties');
      for (i = 0; i < keys.length; i++) {
        key = keys[i];
        var known = false;
        if (key in props) {
          known = true;
          errors = errors.concat(validateSchema(props[key], data[key], path + '.' + key, root));
        }
        for (var pattern in patterns) {
          if ((new RegExp(pattern)).test(key)) {
            known = true;
            errors = errors.concat(validateSchema(patterns[pattern], data[key], path + '.' + key, root));
          }
        }
        if (!known && schema.additionalProperties !== undefined) {
          if (schema.additionalProperties === false) errors.push(path + ' should not have property ' + key);
          else errors = errors.concat(validateSchema(schema.additionalProperties, data[key], path + '.' + key, root));
        }
      }
    }

    if (Array.isArray(schema.allOf)) {
      for (i = 0; i < schema.allOf.length; i++) errors = errors.concat(validateSchema(schema.allOf[i], data, path, root));
    }
    if (Array.isArray(schema.anyOf)) {
      var anyOk = false;
      for (i = 0; i < schema.anyOf.length; i++) if (validateSchema(schema.anyOf[i], data, path, root).length === 0) anyOk = true;
      if (!anyOk) errors.push(path + ' should match at least one schema in anyOf');
    }
    if (Array.isArray(schema.oneOf)) {
      var count = 0;
      for (i = 0; i < schema.oneOf.length; i++) if (validateSchema(schema.oneOf[i], data, path, root).length === 0) count++;
      if (count !== 1) errors.push(path + ' should match exactly one schema in oneOf, matched ' + count);
    }
    if (schema.not !== undefined && validateSchema(schema.not, data, path, root).length === 0) {
      errors.push(path + ' should not match the schema in not');
    }
    return errors;
  }

  // ---- pm.request ----------------------------------------------------------
  (function () {
    var rq = (typeof __pm_request !== "undefined") ? __pm_request : {};
    var headers = {
      get: function (k) { return rq.__headers ? rq.__headers[String(k).toLowerCase()] : undefined; },
    };
    // case-insensitive header lookup
    headers.get = function (k) {
      if (!rq.__headers) return undefined;
      var want = String(k).toLowerCase();
      for (var key in rq.__headers) {
        if (key.toLowerCase() === want) return rq.__headers[key];
      }
      return undefined;
    };
    pm.request = {
      method: rq.method,
      url: rq.url,
      body: rq.body,
      headers: headers,
    };
  })();

  // ---- pm.response ---------------------------------------------------------
  if (typeof __pm_response !== "undefined") {
    var rs = __pm_response;
    var rheaders = {
      get: function (k) {
        var want = String(k).toLowerCase();
        for (var key in rs.__headers) {
          if (key.toLowerCase() === want) return rs.__headers[key];
        }
        return undefined;
      },
    };
    pm.response = {
      code: rs.code,
      status: rs.status,
      responseTime: rs.responseTime,
      headers: rheaders,
      text: function () { return rs.text; },
      json: function () { return JSON.parse(rs.text); },
    };
    // pm.response.to: getter returns a fresh chai assertion on pm.response,
    // enabling pm.response.to.have.status(n) via the registered chai plugin.
    Object.defineProperty(pm.response, 'to', {
      get: function () { return pm.expect(pm.response); },
    });
  }

  // ---- pm.<scope> : environment / globals / collectionVariables / variables -
  function makeScope(scopeName) {
    return {
      get: function (k) {
        var v = (typeof __pm_vars !== "undefined") ? __pm_vars[k] : undefined;
        return v;
      },
      has: function (k) {
        return (typeof __pm_vars !== "undefined") && (__pm_vars[k] !== undefined);
      },
      set: function (k, v) {
        // keep the in-context view consistent so later get() sees the new value
        if (typeof __pm_vars !== "undefined") __pm_vars[k] = String(v);
        __pm_mutate("set", scopeName, String(k), String(v));
      },
      unset: function (k) {
        if (typeof __pm_vars !== "undefined") delete __pm_vars[k];
        __pm_mutate("unset", scopeName, String(k), null);
      },
      replaceIn: function (template) {
        if (typeof template !== "string" || typeof __pm_vars === "undefined") return template;
        return template.replace(/\{\{\s*([^{}]+?)\s*\}\}/g, function (whole, name) {
          return __pm_vars[name] !== undefined ? __pm_vars[name] : whole;
        });
      },
      toObject: function () {
        var out = {};
        if (typeof __pm_vars !== "undefined") {
          for (var k in __pm_vars) out[k] = __pm_vars[k];
        }
        return out;
      },
    };
  }
  pm.environment = makeScope("environment");
  pm.globals = makeScope("globals");
  pm.collectionVariables = makeScope("collection");
  pm.variables = makeScope("variables");

  // ---- pm.info + pm.iterationData ------------------------------------------
  pm.info = (typeof __pm_info !== "undefined") ? __pm_info : {};
  (function () {
    var d = (typeof __pm_data !== "undefined") ? __pm_data : {};
    pm.iterationData = {
      get: function (k) { return d[k]; },
      has: function (k) { return Object.prototype.hasOwnProperty.call(d, k); },
      toObject: function () { return d; },
    };
  })();

  // ---- pm.execution.setNextRequest + legacy postman.* ----------------------
  function _setNext(name) { __pm_set_next(name == null ? null : String(name)); }
  pm.execution = { setNextRequest: _setNext };
  globalThis.postman = {
    setNextRequest: _setNext,
    setEnvironmentVariable: function (k, v) { pm.environment.set(k, v); },
    getEnvironmentVariable: function (k) { return pm.environment.get(k); },
    setGlobalVariable: function (k, v) { pm.globals.set(k, v); },
    getGlobalVariable: function (k) { return pm.globals.get(k); },
  };

  // ---- pm.cookies (v1: read-only jar built from Set-Cookie on the response) --
  (function () {
    var jar = {};
    if (typeof __pm_response !== "undefined" && __pm_response.__headers) {
      var sc = __pm_response.__headers["set-cookie"];
      if (sc) {
        String(sc).split(",").forEach(function (part) {
          var nameVal = part.split(";")[0];
          var eq = nameVal.indexOf("=");
          if (eq > 0) jar[nameVal.slice(0, eq).trim()] = nameVal.slice(eq + 1).trim();
        });
      }
    }
    pm.cookies = {
      has: function (name) { return Object.prototype.hasOwnProperty.call(jar, name); },
      get: function (name) { return jar[name]; },
    };
  })();

  // ---- pm.sendRequest(reqOrUrl, callback): synchronous bridge --------------
  // The native bridge takes a string body only: returns [bodyString, contentType|null].
  function flattenBody(body) {
    if (body === null || body === undefined || typeof body === "string") return [body, null];
    if (typeof body !== "object") return [String(body), null];
    if (body.mode === "urlencoded") {
      var pairs = [];
      var list = body.urlencoded || [];
      for (var i = 0; i < list.length; i++) {
        var p = list[i];
        if (!p || p.disabled || !p.key) continue;
        pairs.push(encodeURIComponent(p.key) + "=" + encodeURIComponent(p.value == null ? "" : p.value));
      }
      return [pairs.join("&"), "application/x-www-form-urlencoded"];
    }
    var raw = body.raw;
    if (raw === null || raw === undefined) return [undefined, null];
    return [typeof raw === "string" ? raw : JSON.stringify(raw), null];
  }

  function hasHeader(headers, name) {
    if (!headers) return false;
    var want = name.toLowerCase();
    if (Array.isArray(headers)) {
      for (var i = 0; i < headers.length; i++) {
        if (headers[i] && String(headers[i].key).toLowerCase() === want) return true;
      }
      return false;
    }
    for (var k in headers) {
      if (k.toLowerCase() === want) return true;
    }
    return false;
  }

  pm.sendRequest = function (spec, cb) {
    if (spec && typeof spec === "object" && spec.body && typeof spec.body === "object") {
      var flat = flattenBody(spec.body);
      var headers = spec.header || spec.headers;
      if (flat[1] && !hasHeader(headers, "content-type")) {
        if (Array.isArray(headers)) {
          headers = headers.concat([{ key: "Content-Type", value: flat[1] }]);
        } else {
          var merged = { "Content-Type": flat[1] };
          for (var hk in headers || {}) merged[hk] = headers[hk];
          headers = merged;
        }
      }
      spec = { url: spec.url, method: spec.method, header: headers, body: flat[0] };
    }
    // __pm_send returns a JSON string: { code, text, ... } or { __error }
    var raw = JSON.parse(__pm_send(spec));
    if (raw && raw.__error) {
      if (cb) cb(new Error(String(raw.__error)), null);
      return;
    }
    var res = {
      code: raw.code,
      status: raw.status,
      responseTime: raw.responseTime,
      text: function () { return raw.text; },
      json: function () { return JSON.parse(raw.text); },
    };
    if (cb) cb(null, res);
  };
})();
