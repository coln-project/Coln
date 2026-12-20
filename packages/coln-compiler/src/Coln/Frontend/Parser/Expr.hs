-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT
{-# LANGUAGE TypeAbstractions #-}

module Coln.Frontend.Parser.Expr where

import Control.Monad (foldM, when)
import Control.Monad.IO.Class (MonadIO)
import Data.List.NonEmpty (NonEmpty (..))
import Data.Set qualified as Set
import FNotation (Ntn)
import FNotation qualified as N

import Coln.Common
import Coln.Core
import Coln.Core.Memoed qualified as M
import Coln.Core.Value qualified as V
import Coln.Elaborator.Coercion
import Coln.Elaborator.Debug
import Coln.Elaborator.Environment
import Coln.Elaborator.Judgment
import Coln.Elaborator.Rules.Builtin qualified as Builtin
import Coln.Elaborator.Rules.Equality qualified as Equality
import Coln.Elaborator.Rules.Function qualified as Function
import Coln.Elaborator.Rules.Initial qualified as Initial
import Coln.Elaborator.Rules.Record qualified as Record
import Coln.Elaborator.Rules.Universe qualified as Universe
import Coln.Elaborator.Rules.Variable qualified as Variable

import Coln.Frontend.Diagnostics

type ParserEnv = DiagnosticEnv ParserCode

definition :: ParserEnv -> Ntn -> Elab (Ntn, Ntn)
definition _ (N.Infix n0 (N.Keyword ":=" _) n1) = pure (n0, n1)
definition e n = unexpectedNotation e n "notation of the form `<head> := <body>`"

annot :: ParserEnv -> Ntn -> Elab (Ntn, Ntn)
annot _ (N.Infix n0 (N.Keyword ":" _) n1) = pure (n0, n1)
annot e n = unexpectedNotation e n "type-annotated expression, e.g. `<pattern> : <type>`"

argBindings :: ParserEnv -> Ntn -> Elab (Span, Mode, [AbsEntry], Typ N)
argBindings e n@(N.Infix n0 (N.Keyword ":" _) n1) = do
  (m, xs) <- modalIdents e Conjunctive n0
  a <- typ e n1
  pure (N.span n, m, xs, a)
argBindings e n = unexpectedNotation e n "argument binding of the form `<names> : <type>`"

unpackArgs :: ParserEnv -> Ntn -> Elab (Name, Span, [(Span, Mode, [AbsEntry], Typ N)])
unpackArgs e (N.Group (xN :| argsN)) = do
  x <- ident e xN
  args <- mapM (argBindings e) argsN
  pure (x, N.span xN, args)

withArgs :: (V.HasEvaluation c) => [(Span, Mode, [AbsEntry], Typ N)] -> (Typ N, Chk c) -> (Typ N, Chk c)
withArgs args base = foldr go base args
 where
  go :: (V.HasEvaluation c) => (Span, Mode, [AbsEntry], Typ N) -> (Typ N, Chk c) -> (Typ N, Chk c)
  go (sp, m, names, a) (t, c) =
    ( Function.formation sp (Function.Binder names m a) t
    , foldr (introArg sp) c names
    )

  introArg :: (V.HasEvaluation c) => Span -> AbsEntry -> Chk c -> Chk c
  introArg sp (Named name) = Function.intro sp name
  introArg sp Anonymous = Function.intro sp "_"

def :: ParserEnv -> Ntn -> Elab (Name, Span, Typ N, Chk D)
def e n = do
  (head_n, body_n) <- definition e n
  (pat_n, ty_n) <- annot e head_n
  (name, nameSpan, args) <- unpackArgs e pat_n
  returnTyp <- typ e ty_n
  body <- chk e body_n
  let (ty, tm) = withArgs args (returnTyp, body)
  pure (name, nameSpan, ty, tm)

debugCommand :: ParserEnv -> Span -> Name -> Ntn -> Elab DebugCommand
debugCommand e _ "showtype" n = do
  s <- syn e "argument to showtype" n
  pure $ ShowType (N.span n) s
debugCommand e _ "showtypeb" n = do
  s <- syn e "argument to showtypeb" n
  pure $ ShowTypeBehavior (N.span n) s
debugCommand e _ "showlevel" n = do
  ty <- typ e n
  pure $ ShowLevel (N.span n) ty
debugCommand e _ "expand" n = do
  s <- syn e "argument to expand" n
  pure $ Expand (N.span n) s
debugCommand e sp "assert_eq" (N.Infix lhs (N.Keyword "=" _) rhs) =
  AssertEq sp <$> syn e "left side of assert_eq" lhs <*> syn e "right side of assert_eq" rhs
debugCommand e _ "assert_eq" n = unexpectedNotation e n "conversion assertion `<expression> = <expression>`"
debugCommand e sp x _ = unknownCommand e sp x

binderIdent :: ParserEnv -> Ntn -> Elab AbsEntry
binderIdent _ (N.Ident "_" _) = pure Anonymous
binderIdent _ (N.Ident x _) = pure (Named x)
binderIdent e n = unexpectedNotation e n "identifier or _"

modalIdents :: ParserEnv -> Mode -> Ntn -> Elab (Mode, [AbsEntry])
modalIdents e def n@(N.Group (first :| rest)) = do
  (mode, names) <- case first of
    N.Mode "i" _ -> pure (Inductive, rest)
    N.Mode "c" _ -> pure (Conjunctive, rest)
    N.Mode _ sp -> failWith e sp UnknownMode "unknown mode"
    _ -> pure (def, first : rest)
  case names of
    [] -> unexpectedNotation e n "one or more identifiers after mode annotation"
    _ -> (mode,) <$> traverse (binderIdent e) names

binder :: ParserEnv -> Ntn -> Elab Function.Binder
binder e = \case
  N.Infix names (N.Keyword ":" _) arg -> do
    (mode, xs) <- modalIdents e Inductive names
    Function.Binder xs mode <$> typ e arg
  n -> Function.Binder [Anonymous] Inductive <$> typ e n

fieldIdent :: ParserEnv -> Ntn -> Elab (Name, Span)
fieldIdent e n@(N.Ident "_" _) = unexpectedNotation e n "non _ identifier"
fieldIdent _ (N.Ident x sp) = pure (x, sp)
fieldIdent e n = unexpectedNotation e n "identifier"

-- A signature shares one namespace across field groups and definitions.
recordFields :: ParserEnv -> (Ntn -> Elab ([(Name, Span)], a)) -> [Ntn] -> Elab [a]
recordFields e parseField = go Set.empty
 where
  go _ [] = pure []
  go seen (n : rest) = do
    (names, field) <- parseField n
    seen' <- foldM checkName seen names
    (field :) <$> go seen' rest

  checkName seen (x, sp) = do
    when (Set.member x seen) $
      failWith e sp DuplicateRecordMember ("duplicate record member" <+> dpretty x)
    pure (Set.insert x seen)

recordDecl :: ParserEnv -> Ntn -> Elab ([(Name, Span)], Record.RecordDeclaration)
recordDecl e (N.Infix (N.Group xs) (N.Keyword ":" _) n) = do
  names <- traverse (fieldIdent e) (toList xs)
  t <- typ e n
  pure (names, Record.FieldDeclaration (map fst names) t)
recordDecl e (N.Decl "def" n sp) = do
  (x, xsp, t, c) <- def e n
  pure ([(x, xsp)], Record.MemberDefinition sp x t c)
recordDecl e (N.MDecl _ "def" _ sp) =
  failWith e sp UnknownModifiers "definitions inherit the enclosing mode and do not accept modifiers"
recordDecl e (N.Decl c n sp) =
  ([],) . Record.RecordDebug <$> debugCommand e sp c n
recordDecl e n = unexpectedNotation e n "field declaration `<fieldname> : <type>` or definition `def <name> : <type> := <body>`"

fieldSetting :: (V.HasEvaluation c) => ParserEnv -> Ntn -> Elab ([(Name, Span)], Record.FieldSetting c)
fieldSetting e (N.Infix (N.Ident x sp) (N.Keyword ":=" _) body) = do
  c <- chk e body
  pure ([(x, sp)], Record.FieldSetting x c sp)
fieldSetting e n = unexpectedNotation e n "field setting of the form `<fieldname> := <expr>`"

ident :: ParserEnv -> Ntn -> Elab Name
ident _ (N.Ident x _) = pure x
ident e n = unexpectedNotation e n "identifier"

unexpectedNotation :: (MonadIO m) => ParserEnv -> Ntn -> DDoc -> m a
unexpectedNotation e n c = do
  let msg = "unexpected notation for" <+> c <> ":" <+> N.head n
  failWith e (N.span n) UnexpectedNotation msg

unknownCommand :: (MonadIO m) => ParserEnv -> Span -> Name -> m a
unknownCommand e sp x = do
  let msg = "unknown command:" <+> dpretty x
  failWith e sp UnknownCommand msg

fromSynN :: (V.HasEvaluation c) => Syn N -> Judgment c
fromSynN @c s = case V.scase @c of
  SNominative -> FromSyn s
  SDescriptive -> FromSyn $ Syn \e -> do
    (a, m) <- s.elab (e{target = TargetAnonymous})
    pure (a, M.is m)

fromSynD :: (V.HasEvaluation c) => ParserEnv -> Span -> Syn D -> Elab (Judgment c)
fromSynD @c e sp s = case V.scase @c of
  SNominative -> do
    let msg = "expected nominative expression, got descriptive expression"
    failWith e sp UnexpectedDescriptive msg
  SDescriptive -> pure $ FromSyn s

fromTypN :: (V.HasEvaluation c) => Typ N -> Judgment c
fromTypN @c t = case V.scase @c of
  SNominative -> FromTyp t
  SDescriptive -> FromTyp $ Typ \e -> do
    m <- t.elab (e{target = TargetAnonymous})
    pure $ M.isTy m

fromTypD :: (V.HasEvaluation c) => ParserEnv -> Span -> Typ D -> Elab (Judgment c)
fromTypD @c e sp t = case V.scase @c of
  SNominative -> do
    let msg = "expected nominative type, got descriptive type"
    failWith e sp UnexpectedDescriptive msg
  SDescriptive -> pure $ FromTyp t

expr :: (V.HasEvaluation c) => ParserEnv -> Ntn -> Elab (Judgment c)
expr e n = case n of
  N.Ident name s -> pure $ fromSynN $ Variable.find s name
  N.Juxt (N.Keyword "init" _) n -> do
    t <- typ e n
    fromSynD e (N.span n) (Initial.create (N.span n) t)
  N.Juxt n0 n1 -> do
    s <- syn e "target of elimination" n0
    fromSynN <$> elim e s n1
  N.Keyword "Set" _ -> pure $ fromTypN $ Universe.formation SetU
  N.Keyword "Prop" _ -> pure $ fromTypN $ Universe.formation PropU
  N.Keyword "Int" _ -> pure $ fromTypN $ Builtin.formation BuiltinInt
  N.Keyword "String" _ -> pure $ fromTypN $ Builtin.formation BuiltinString
  N.Infix arg n@(N.Keyword "->" _) body ->
    fromTypN <$> (Function.formation (N.span n) <$> binder e arg <*> typ e body)
  N.Infix arg n@(N.Keyword "=>" _) body ->
    FromChk "lambda expression"
      <$> (Function.intro (N.span n) <$> ident e arg <*> chk e body)
  n@(N.Infix lhs (N.Keyword "=" _) rhs) ->
    fromTypN
      <$> ( Equality.formation (N.span n)
              <$> syn e "term in equality" lhs
              <*> syn e "term in equality" rhs
          )
  N.Block "sig" Nothing ns _ -> do
    t <- Record.formation <$> recordFields e (recordDecl e) ns
    fromTypD e (N.span n) t
  N.Block "struct" Nothing ns s ->
    FromChk "struct expression" <$> (Record.intro s <$> recordFields e (fieldSetting e) ns)
  N.Int i _ -> pure $ fromSynN $ Builtin.intro $ LitInt i
  N.String s _ -> pure $ fromSynN $ Builtin.intro $ LitString s
  n -> unexpectedNotation e n "expression"

syn :: (V.HasEvaluation c) => ParserEnv -> DDoc -> Ntn -> Elab (Syn c)
syn e use n = intoSyn use (N.span n) <$> expr e n

chk :: (V.HasEvaluation c) => ParserEnv -> Ntn -> Elab (Chk c)
chk e n = intoChk (N.span n) <$> expr e n

typ :: ParserEnv -> Ntn -> Elab (Typ N)
typ e n = intoTyp (N.span n) <$> expr e n

elim :: ParserEnv -> Syn N -> Ntn -> Elab (Syn N)
elim e j = \case
  N.Field x s -> pure $ Record.elim s j x
  arg -> Function.elim (N.span arg) j <$> chk e arg
