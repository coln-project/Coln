# CEP 0000: Properties

## motivation

definitions in mathematics and computer science often have a "parent
definition". an object required to exist in order to even talk about the
definition in the first place.

for example: the center of a group, requires a group in order to be defined. the
current way to write down these kinds of definitions in Coln is to just make
them a standalone definition (every definition in Coln is standalone at the
moment) with the group being a parameter of it:

```coln
def Center(G : Group) : AbelianGroup := ...
```

this presents a problem when one now also wants to use the name `Center` for
other definitions that also ought to have that name. for example, the center of
a ring:

```coln
def Center(R : Ring) : CommutativeRing := ...
```

there are two ways around it:
1. rename both `Center` definitions to remove the conflict: `Ring_Center` &
   `Group_Center`.
2. have them defined in different modules and refer to their qualified paths
   when using both: `Rings/Center` & `Groups/Center`.

however both of these are somewhat dissatisfying, as they lead to longer
expressions.

another problem that this results in is the proliferation of "expression-style"
proofs. for example, consider:

```coln
def Group_Center_Ring_mul_is_Ring_mul_Ring_Center
  (R : Ring)
  : Group_Center (Mul_Group R) = Mul_Group (Ring_Center R)
  := ...
```

with more nestings of expressions it is more difficult to express sequential
steps in proofs.

## user-level explanation

Coln allows associating a definition with another definition. these are called
*properties*.

To declare a property, simply write `prop`, followed by a single typed
argument called the *receiver*, and then the name of the property:

```coln
prop (G : Group) Center := ...
```

The name of a property must be unique in all properties of that receiver type.
However, one is allowed to use the same name on a different receiver:

```coln
prop (R : Ring) Center := ...
```

A property can be imported like any other definition, the name used to import it
is `path/to/defining/namespace/Receiver^Name`. So in the above example, one
could import it via `Algebra/Groups/Group^Center`.

To apply a property to a value of its receiver, one writes `recv^Name`, for
example:

```coln
def using_group_center(G : Group) : AbelianGroup := G^Center
```

When one wants to pass a property as an argument to a higher order function, one
can use `(^Name)`, for example:

```coln
def higher_order((G : Group) -> AbelianGroup) : Set := ...

def using_higher_order : Set := higher_order (^Center)
```

This usage of `Center` relies on the fact that `higher_order` specifies `Group`
as a concrete type. Using `^Name` on inferred types might result in inference
failures.

## implementation-level explanation

TODO

## alternatives

### notations

There are several choices of syntax that are somewhat arbitrary and can be
changed:

- `.` instead of `^`: this would make it confusible with record field access.
  many existing programming languages allow this for defining methods. however,
  most of them are not functional languages, so a method is always
  differentiated from a field due to the immediately following parentheses.

- `impl` or `prop` block instead of a keyword:
  ```coln
  prop (G : Group) {
      def Center : AbelianGroup := ...
  }
  ```
  - this helps with immediately noticing that this is defining a property due to
    the indentation.
  - might fit better with other syntax constructs that one would want to have
    around creating definitions

- no `prop` keyword & implicit `self`: `def Group^Center : AbelianGroup := ...`
  - this alternative allows referring to the receiver by using `self`
  - I dislike the implicitness of it

## further questions

- does this feature require or strongly suggest the addition of a polymorphism
  feature?
