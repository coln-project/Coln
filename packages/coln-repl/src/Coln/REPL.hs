-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.REPL (runRepl) where

import Coln.Common
import Coln.Core.Globals
import Coln.Core.Memoed
import Coln.Core.Params (CtxShape (..), DefinitionScope (..), Mode (..), N)
import Coln.Core.Print (DPrettyWithNames (dprettyWithNames), prtIn)
import Coln.Diagnostics
import Coln.Elaborator.Environment (emptyElabEnv)
import Coln.Elaborator.Judgment (Syn (..), execElab, runElab)
import Coln.Frontend.Notation
import Coln.Frontend.Parser (decl, syn)
import Control.Monad
import Control.Monad.State.Strict
import Control.Monad.Writer
import Data.Bifunctor
import Data.Char
import Data.Foldable
import Data.Function
import Data.Functor
import Data.Functor.Contravariant
import Data.List hiding (lookup)
import Data.Map.Ordered qualified as OMap
import Data.Text qualified as T
import Data.Text.IO qualified as T
import Diagnostician.Terminal (terminalReporter)
import FNotation
import Prettyprinter
import Prettyprinter.Render.Text
import System.Console.Repline
import System.IO
import Prelude hiding (lex, lookup, read)

type Repl = HaskelineT (StateT Globals IO)

runRepl :: IO ()
runRepl =
  flip evalStateT emptyGlobals $
    evalRepl banner runCmd opts (Just cmdPrefix) (Just multiCmd) completer start finish
 where
  banner = \case
    SingleLine -> pure "coln> "
    MultiLine -> pure "| "
  runCmd = dontCrash . eval . newFile "<interactive>" . (<> "\n") . T.pack
  opts =
    map
      (second \f s -> dontCrash $ f $ strip s)
      [ ("source", \fp -> eval . newFile fp =<< liftIO (T.readFile fp))
      , ("list", const $ liftIO . putDoc . (<+> "\n") . prettyDecls =<< get)
      ]
   where
    strip = dropWhileEnd isSpace . dropWhile isSpace
  cmdPrefix = ':'
  multiCmd = "multiline"
  completer =
    Prefix
      ( wordCompleter \s -> do
          names <- gets $ fmap fst . OMap.assocs . (.definitions)
          let nameStrings = map (\n -> mconcat ((<> "/") . T.unpack <$> n.init) <> T.unpack n.last) names
          pure $ filter (s `isPrefixOf`) $ cmdStrings <> nameStrings
      )
      [ (":source", fileCompleter)
      , (":list", \_ -> pure ("", []))
      ]
   where
    cmdStrings = map (cmdPrefix :) $ map fst opts <> [multiCmd]
  start = liftIO $ putStrLn "Welcome to the Coln REPL!"
  finish = liftIO (putStrLn "Goodbye!") >> pure Exit

eval :: File -> Repl ()
eval file = do
  ntns <- liftIO $ read readConfig (reporter ReaderCode) file =<< lex lexConfig (reporter LexerCode) file
  ((), newDeclNames) <- runWriterT $ for_ ntns \ntn -> do
    ge <- get
    let
      diagEnv = envFor id
    case ntn of
      -- register declaration
      Decl name _ _ -> do
        put =<< liftIO (execElab (decl diagEnv ntn) ge)
        tell [name]
      -- ignore realms
      Block "realm" _ _ _ -> pure ()
      -- evaluate expression
      _ ->
        liftIO do
          let elabEnv = emptyElabEnv (envFor ElaboratorCode) Conjunctive
          let elaborate = do
                ntnSyn <- (syn @N) (contramap ParserCode diagEnv) "" ntn
                ntnSyn.elab elabEnv
          ((t, m), _) <- runElab elaborate ge
          putDoc $ prtIn elabEnv m <+> ":" <+> prtIn elabEnv t <+> "\n"

  when (not $ null newDeclNames) $ liftIO $ putStrLn $ show (length newDeclNames) <> " declarations added."
 where
  envFor :: (Code a') => (a -> a') -> DiagnosticEnv a
  envFor f = DiagnosticEnv (reporter f) file
  reporter translator = contramap translator $ terminalReporter stdout

prettyEntry :: (Name, Definition Global) -> DDoc
prettyEntry (x, Definition t a _ _ _) =
  vsep
    [ "global entry named" <+> dpretty x
    , "type:" <+> prtIn (CtxShape 0 BwdNil) a
    , "value:" <+> dprettyWithNames mempty t.stx
    ]

prettyRealm :: (Name, Realm) -> DDoc
prettyRealm (x, r) =
  vsep
    [ "realm named" <+> dpretty x
    , "generators:" <+> dpretty r
    ]

prettyDecls :: Globals -> DDoc
prettyDecls ge =
  vsep $
    (prettyEntry <$> OMap.assocs ge.definitions)
      ++ (prettyRealm <$> OMap.assocs ge.realms)
